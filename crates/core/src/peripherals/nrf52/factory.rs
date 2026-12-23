// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
//
// This software is released under the MIT License.
// See the LICENSE file in the project root for full license information.

//! Data-driven factory for the Nordic nRF52 peripheral family.
//!
//! [`try_build`] owns the nRF52 / nRF52840 peripheral arms that used to live
//! inline in `bus::from_config`, so that central match stops carrying one
//! family's worth of peripherals (mirrors `peripherals::esp32s3::factory`).

use crate::Peripheral;
use labwired_config::{PeripheralConfig, SystemManifest};

/// Build an nRF52 peripheral model for `canonical_type`, or `None` if this
/// family does not own that type (so `from_config` falls through to the
/// generic match). `manifest` is consulted for external I²C devices attached to
/// a TWIM controller. `chip_map` is the resolved peripheral memory map, for the
/// models that must address a *sibling* peripheral (GPIOTE → the GPIO ports)
/// and so would otherwise keep a second, unenforced copy of the chip YAML's
/// base addresses in Rust.
pub fn try_build(
    canonical_type: &str,
    p_cfg: &PeripheralConfig,
    manifest: &SystemManifest,
    bus_trace: &crate::bus::bus_trace::BusTrace,
    chip_map: crate::peripherals::chip_map::ChipMap<'_>,
) -> Option<Box<dyn Peripheral>> {
    let dev: Box<dyn Peripheral> = match canonical_type {
        "nrf52840_uart" => {
            let uarte = crate::peripherals::nrf52::uarte::Nrf52Uarte::with_interconnects(
                p_cfg.base_address,
                chip_map.base_of("ppi"),
                chip_map.base_of("dppic"),
            );
            // `bootloader_rx_running: true`: see `with_bootloader_rx_running`.
            let handed_over = p_cfg
                .config
                .get("bootloader_rx_running")
                .and_then(|v| v.as_bool())
                == Some(true);
            Box::new(if handed_over {
                uarte.with_bootloader_rx_running()
            } else {
                uarte
            })
        }
        "nrf5340_dppic" => Box::new(crate::peripherals::nrf52::dppic::NrfDppic::new()),
        "nrf52840_rtc" | "nrf52_rtc" => {
            // RTC1/RTC2 have 4 CC; RTC0 has 3 (default).
            let num_cc: usize = p_cfg
                .config
                .get("num_cc")
                .and_then(|v| v.as_u64())
                .map(|n| n as usize)
                .unwrap_or(3);
            Box::new(crate::peripherals::nrf52::rtc::Nrf52Rtc::new_with_cc(
                num_cc,
            ))
        }
        "nrf52840_rng" | "nrf52_rng" => Box::new(crate::peripherals::nrf52::rng::Nrf52Rng::new()),
        "nrf52840_watchdog" | "nrf52_watchdog" | "nrf52_wdt" => {
            Box::new(crate::peripherals::nrf52::wdt::Nrf52Wdt::new())
        }
        "nrf52840_ppi" | "nrf52_ppi" => Box::new(crate::peripherals::nrf52::ppi::Nrf52Ppi::new()),
        "nrf52840_pdm" | "nrf52_pdm" => Box::new(crate::peripherals::nrf52::pdm::Nrf52Pdm::new()),
        "nrf52_gpiote" | "nrf52840_gpiotasksevents" => {
            // GPIOTE drives pads that live in the GPIO ports' MMIO windows, so
            // it needs its siblings' base addresses. They come from the chip
            // descriptor via `chip_map`, never from a constant in this crate:
            // the nRF52840 YAML remaps `gpio1` off its raw-silicon base and a
            // hardcoded copy silently wrote into gpio0's window instead.
            Box::new(crate::peripherals::nrf52::gpiote::Nrf52Gpiote::new(
                chip_map,
            ))
        }
        "nrf52840_ecb" | "nrf52_ecb" => Box::new(crate::peripherals::nrf52::ecb::Nrf52Ecb::new()),
        "nrf52_clock" => Box::new(crate::peripherals::nrf52::clock::Nrf52Clock::new()),
        "nrf52840_temp" | "nrf52_temp" => {
            Box::new(crate::peripherals::nrf52::temp::Nrf52Temp::new())
        }
        "nrf51_adc" => Box::new(super::nrf51_adc::Nrf51Adc::default()),
        "nrf52840_adc" | "nrf52840_saadc" | "nrf52_saadc" => {
            use crate::peripherals::nrf52::saadc::Nrf52Saadc;
            // `layout: nrf54l` with `ain_pins: [<port * 32 + pin> x 8]`.
            let mut saadc = match p_cfg.config.get("layout").and_then(|v| v.as_str()) {
                Some("nrf54l") => {
                    let pins: Option<Vec<u8>> = p_cfg
                        .config
                        .get("ain_pins")
                        .and_then(|v| v.as_sequence())
                        .map(|s| {
                            s.iter()
                                .filter_map(|p| p.as_u64()?.try_into().ok())
                                .collect()
                        });
                    let pins = pins.and_then(|p| <[u8; 8]>::try_from(p).ok());
                    if pins.is_none() {
                        tracing::error!(
                            "saadc '{}': layout nrf54l wants ain_pins: [<port * 32 + pin> x 8]",
                            p_cfg.id
                        );
                    }
                    Nrf52Saadc::nrf54l(pins.unwrap_or([u8::MAX; 8]))
                }
                Some(other) => {
                    tracing::error!(
                        "saadc '{}': unknown layout '{}' (known: nrf54l); using the nRF52 layout",
                        p_cfg.id,
                        other
                    );
                    Nrf52Saadc::new()
                }
                None => Nrf52Saadc::new(),
            };
            // Board-level static input voltages: `input_mv: { <AIN 0..7>: <mV> }`.
            if let Some(map) = p_cfg.config.get("input_mv").and_then(|v| v.as_mapping()) {
                for (k, v) in map {
                    let set = match (k.as_u64(), v.as_u64()) {
                        (Some(ain), Some(mv)) if ain < 8 && mv <= u64::from(u16::MAX) => {
                            saadc.set_adc_channel_input(ain as u8, mv as u16)
                        }
                        _ => false,
                    };
                    if !set {
                        tracing::error!(
                            "saadc '{}': input_mv wants {{ <AIN 0..7>: <mV> }}",
                            p_cfg.id
                        );
                    }
                }
            }
            Box::new(saadc)
        }
        "nrf52840_pwm" | "nrf52_pwm" => Box::new(crate::peripherals::nrf52::pwm::Nrf52Pwm::new()),
        "nrf52840_qspi" | "nrf52_qspi" => {
            Box::new(crate::peripherals::nrf52::qspi::Nrf52Qspi::new())
        }
        "nrf52840_nfct" | "nrf52_nfct" => {
            Box::new(crate::peripherals::nrf52::nfct::Nrf52Nfct::new())
        }
        "nrf51_ficr" => Box::new(crate::peripherals::nrf52::ficr::Nrf52Ficr::nrf51822()),
        "nrf52840_ficr" | "nrf52_ficr" => {
            // `part_code` / `part_revision`: the words at 0x130 / 0x134.
            let word =
                |key: &str| p_cfg.config.get(key).and_then(|v| v.as_u64()).unwrap_or(0) as u32;
            Box::new(
                crate::peripherals::nrf52::ficr::Nrf52Ficr::new()
                    .with_part_revision(word("part_code"), word("part_revision")),
            )
        }
        "nrf52840_uicr" | "nrf52_uicr" => {
            Box::new(crate::peripherals::nrf52::uicr::Nrf52Uicr::new())
        }
        "nrf52840_nvmc" | "nrf52_nvmc" => {
            // `page_size`: erase granularity in bytes. Absent = the nRF52's
            // 4 KiB; the nRF51 chip sets 1024 (nRF51 RM v3.0, NVMC).
            let page_size = p_cfg
                .config
                .get("page_size")
                .and_then(|v| v.as_u64())
                .unwrap_or(crate::peripherals::nrf52::nvmc::NRF52_PAGE_SIZE);
            Box::new(crate::peripherals::nrf52::nvmc::Nrf52Nvmc::with_page_size(
                page_size,
            ))
        }
        "nrf52840_egu" | "nrf52_egu" => Box::new(crate::peripherals::nrf52::egu::Nrf52Egu::new()),
        "nrf52840_comp" | "nrf52_comp" => {
            Box::new(crate::peripherals::nrf52::comp::Nrf52Comp::new())
        }
        "nrf52840_lpcomp" | "nrf52_lpcomp" => {
            Box::new(crate::peripherals::nrf52::lpcomp::Nrf52Lpcomp::new())
        }
        "nrf52840_qdec" | "nrf52_qdec" => {
            Box::new(crate::peripherals::nrf52::qdec::Nrf52Qdec::new())
        }
        "nrf52840_i2s" | "nrf52_i2s" => Box::new(crate::peripherals::nrf52::i2s::Nrf52I2s::new()),
        "nrf52840_mwu" | "nrf52_mwu" => Box::new(crate::peripherals::nrf52::mwu::Nrf52Mwu::new()),
        "nrf52840_aar" | "nrf52_aar" => Box::new(crate::peripherals::nrf52::aar::Nrf52Aar::new()),
        "nrf52840_ccm" | "nrf52_ccm" => Box::new(crate::peripherals::nrf52::ccm::Nrf52Ccm::new()),
        "nrf52840_bprot" | "nrf52_bprot" => {
            Box::new(crate::peripherals::nrf52::bprot::Nrf52Bprot::new())
        }
        "nrf52840_radio" | "nrf52_radio" => {
            use super::radio::Nrf52Radio;
            Box::new(match p_cfg.config.get("layout") {
                None => Nrf52Radio::new(),
                Some(layout) if layout.as_str() == Some("nrf54l") => Nrf52Radio::nrf54l(),
                Some(_) => return None,
            })
        }
        "nrf52840_usbd" | "nrf52_usbd" => {
            let flag = |key: &str| p_cfg.config.get(key).and_then(|v| v.as_bool()) == Some(true);
            let mut usbd = crate::peripherals::nrf52::usbd::Nrf52Usbd::new()
                .with_power(chip_map.base_of("clock"));
            usbd.set_anomaly_187(flag("anomaly_187"));
            // `host: true` plugs the cable in (VBUS and a scripted host).
            usbd.set_host_enabled(flag("host"));
            // `host_steps:` run after enumeration (usb_host::parse_host_steps).
            if let Some(steps) = p_cfg.config.get("host_steps") {
                match crate::peripherals::usb_host::parse_host_steps(steps) {
                    Ok(steps) => usbd.queue_host_steps(steps),
                    Err(e) => tracing::error!("nrf52_usbd host_steps: {e}"),
                }
            }
            Box::new(usbd)
        }
        "nrf52840_acl" | "nrf52_acl" => Box::new(crate::peripherals::nrf52::acl::Nrf52Acl::new()),
        "nrf52840_cryptocell" | "nrf52_cryptocell" => {
            Box::new(crate::peripherals::nrf52::cryptocell::Nrf52Cryptocell::new())
        }
        "nrf52840_usbregulator" | "nrf52_usbregulator" => {
            Box::new(crate::peripherals::nrf52::usbregulator::Nrf52UsbRegulator::new())
        }
        "nrf52840_spis" | "nrf52_spis" => {
            Box::new(crate::peripherals::nrf52::spis::Nrf52Spis::new())
        }
        "nrf52840_twis" | "nrf52_twis" => {
            Box::new(crate::peripherals::nrf52::twis::Nrf52Twis::new())
        }
        "nrf52840_twim" | "nrf52_twim" => {
            let mut twim = crate::peripherals::nrf52::twim::Nrf52Twim::new();
            for ext in &manifest.external_devices {
                if ext.connection != p_cfg.id {
                    continue;
                }
                // Kits attach through the universal pass after this peripheral
                // is on the bus. Building them here would mean a second home
                // for the type (and double-attach when both paths fire). Only
                // factory-only residue (mux, shm_i2c, …) is assembled here.
                if crate::peripherals::kit::registry::lookup(&ext.r#type).is_some() {
                    continue;
                }
                // `build_i2c_tree` assembles a TCA9548A bus switch together
                // with everything wired behind it, so what is pushed onto the
                // TWIM is one unit. The topology was validated in
                // `SystemBus::from_config` before this factory ran, so an Err
                // here is a build failure, not a wiring mistake.
                match crate::peripherals::components::build_i2c_tree(manifest, ext).unwrap_or_else(
                    |e| {
                        tracing::error!("twim i2c tree for '{}': {e}", ext.id);
                        None
                    },
                ) {
                    Some(device) => {
                        tracing::info!(
                            "twim attach: '{}' (type={}) -> '{}'",
                            ext.id,
                            ext.r#type,
                            p_cfg.id
                        );
                        // Wrap through the single trace helper before the raw
                        // push — same contract as the bus choke point, since the
                        // factory attaches before the peripheral is on the bus.
                        twim.push_slave(crate::bus::bus_trace::wrap_i2c(
                            &p_cfg.id, bus_trace, device,
                        ));
                    }
                    None => {
                        tracing::warn!(
                            "twim attach skipped: unknown device type '{}' \
                                         for external id '{}' on bus '{}'",
                            ext.r#type,
                            ext.id,
                            p_cfg.id
                        );
                    }
                }
            }
            Box::new(twim)
        }
        // nRF52 serial-instance mux: SPIM0/TWIM0 at a single MMIO base.
        // ENABLE=6 selects TWIM, ENABLE=7 selects SPIM (nRF52840 PS §6.31/§6.30).
        "nrf52_serial_instance" => {
            let mut inst = crate::peripherals::nrf52::serial_instance::Nrf52SerialInstance::new();
            for ext in &manifest.external_devices {
                if ext.connection != p_cfg.id {
                    continue;
                }
                // Try I²C device first. Kits attach later via the universal
                // pass (see TWIM arm above).
                if crate::peripherals::kit::registry::lookup(&ext.r#type).is_some() {
                    continue;
                }
                // See the TWIM arm above: `build_i2c_tree` assembles a bus
                // switch with its downstream devices into one unit.
                if let Some(device) = crate::peripherals::components::build_i2c_tree(manifest, ext)
                    .unwrap_or_else(|e| {
                        tracing::error!("serial-instance i2c tree for '{}': {e}", ext.id);
                        None
                    })
                {
                    tracing::info!(
                        "serial-instance i2c attach: '{}' (type={}) -> '{}'",
                        ext.id,
                        ext.r#type,
                        p_cfg.id
                    );
                    inst.attach_i2c(crate::bus::bus_trace::wrap_i2c(
                        &p_cfg.id, bus_trace, device,
                    ));
                } else {
                    tracing::warn!(
                        "serial-instance attach skipped: unknown device type '{}' \
                         for external id '{}' on bus '{}'",
                        ext.r#type,
                        ext.id,
                        p_cfg.id
                    );
                }
            }
            Box::new(inst)
        }
        _ => return None,
    };
    Some(dev)
}
