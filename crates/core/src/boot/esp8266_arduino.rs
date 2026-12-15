// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

//! ELF fast boot for the ESP8266 NONOS SDK and Arduino core.
//!
//! The ELF's app_entry allocates the continuation and initialises UMM. At
//! call_user_start_local we skip radio/PHY bring-up, run the SDK's own FRC2
//! setup and user_init, then invoke the registered init-done callback. From
//! there the firmware runs constructors, schedules loop_task and switches
//! stacks via cont_run. No sketch entry points or delays are intercepted.

use crate::bus::SystemBus;
use crate::cpu::{xtensa_regs::Ps, XtensaLx7};
use crate::peripherals::esp8266::{flash, rom};
use crate::system::node::parse_elf_image;
use crate::system::xtensa::{
    attach_esp32_external_devices, configure_esp8266_flash, ESP8266_FLASH_SIZE,
    ESP8266_FLASH_XIP_BASE, ESP8266_GPIO_BASE, ESP8266_SPI0_BASE,
};
use crate::{Bus, Cpu, SimResult, SimulationError};
use anyhow::{ensure, Context};
use labwired_config::{ChipDescriptor, SystemManifest};
use std::sync::Arc;

const DRAM: u64 = 0x3ffe_8000;
const IRAM: u64 = 0x4010_0000;

/// One copy of the volatile load image per machine. The blank parts include
/// .bss, the heap, ROM scratch space and both stacks. Flash and RTC user
/// memory deliberately do not participate in a software reset.
struct ResetImage {
    dram: Vec<u8>,
    iram: Vec<u8>,
    entry: u32,
    mhz: u32,
    rst_if: Option<u32>,
}

impl ResetImage {
    fn enter(&self, cpu: &mut XtensaLx7, bus: &mut dyn Bus, warm: bool) -> SimResult<()> {
        cpu.reset(bus)?;
        for (name, data) in [("dram", &self.dram), ("iram", &self.iram)] {
            let mut result = Err(SimulationError::Other(format!("missing {name}")));
            bus.with_peripheral_mut(name, &mut |p| result = p.restore_runtime_snapshot(data));
            result?;
        }

        // Stop, reload and acknowledge both timers. Pending scheduler
        // wakes re-evaluate these registers before publishing an IRQ.
        bus.write_u32(0x3ff0_0004, 0)?;
        for offset in [8, 0, 12, 0x28, 0x20, 0x2c, 0x30] {
            bus.write_u32(0x6000_0600 + offset, 0)?;
        }
        bus.write_u32(0x3ff2_0c00, 0)?;
        if warm {
            // Release pads without dropping attached devices, external
            // levels, UART transcripts or the logic capture.
            for addr in [0x6000_030c, 0x6000_0300, 0x6000_0774, 0x6000_0768] {
                bus.write_u32(addr, 0)?;
            }
            for n in 0..16 {
                bus.write_u32(0x6000_0328 + n * 4, 0)?;
                bus.write_u32(0x6000_0804 + n * 4, 0)?;
            }
            bus.write_u32(0x6000_0324, 0xffff)?;
            if let Some(addr) = self.rst_if {
                rom::wr(bus, addr, 4)?; // REASON_SOFT_RESTART
            }
        }
        // Restoring all of DRAM also replaces the ROM's MMIO base cells.
        // Reinstall them for both cold starts and software restarts.
        rom::seed_peripheral_bases(bus, ESP8266_GPIO_BASE as u32, ESP8266_SPI0_BASE as u32)?;
        rom::seed_data(bus, self.mhz, ESP8266_FLASH_SIZE)?;
        cpu.ps = Ps::from_raw(0x20); // UM, CALL0, interrupts unmasked
        cpu.set_sp(0x3fff_fff0);
        cpu.set_pc(self.entry);
        Ok(())
    }
}

/// Build a single LX106 at the ELF entry. Used by CLI run/test, world
/// nodes, the portable builder and WASM before they attach their consoles.
pub fn boot_elf(
    chip: &ChipDescriptor,
    manifest: &SystemManifest,
    bytes: &[u8],
) -> anyhow::Result<(SystemBus, XtensaLx7)> {
    let image = parse_elf_image(bytes)?;
    ensure!(
        chip.is_esp8266() && image.arch == crate::Arch::XtensaLx7,
        "expected ESP8266 Xtensa ELF"
    );
    let elf = goblin::elf::Elf::parse(bytes)?;
    let symbol = |name: &str| {
        elf.syms
            .iter()
            .find(|s| s.st_value != 0 && elf.strtab.get_at(s.st_name) == Some(name))
            .map(|s| s.st_value as u32)
    };
    let mut bus = SystemBus::new();
    bus.cpu_hz = manifest.cpu_hz.unwrap_or(chip.cpu_hz);
    let backing = flash::new_flash_backing(ESP8266_FLASH_SIZE);
    let mut cpu = configure_esp8266_flash(&mut bus, backing.clone());
    bus.attach_chip_io_levels(chip);
    bus.attach_chip_analog_pins(chip);
    bus.attach_debug_schemas(chip, manifest);
    attach_esp32_external_devices(&mut bus, manifest)?;
    bus.refresh_peripheral_index();
    let mut reset = ResetImage {
        dram: vec![0; 0x18000],
        iram: vec![0; 0x10000],
        entry: image.entry_point.try_into()?,
        mhz: (bus.cpu_hz / 1_000_000) as u32,
        rst_if: symbol("rst_if"),
    };
    {
        let mut flash = backing.lock().unwrap_or_else(|e| e.into_inner());
        for segment in image.segments {
            let addr = segment.start_addr;
            let (base, region) = if addr >= ESP8266_FLASH_XIP_BASE {
                (ESP8266_FLASH_XIP_BASE, &mut *flash)
            } else if addr >= IRAM {
                (IRAM, &mut reset.iram)
            } else {
                (DRAM, &mut reset.dram)
            };
            let dst = addr
                .checked_sub(base)
                .and_then(|off| usize::try_from(off).ok())
                .and_then(|off| region.get_mut(off..))
                .and_then(|dst| dst.get_mut(..segment.data.len()))
                .with_context(|| format!("unmapped ESP8266 ELF segment at {addr:#x}"))?;
            dst.copy_from_slice(&segment.data);
        }
    }

    // CHEAT(SKIP): replace only the SDK handoff and radio shutdown; real: Espressif NONOS-SDK calls Wi-Fi PHY/RF init in call_user_start_local before user_init and shuts down radio in wifi_set_opmode_current. Keep
    // app_entry, user_init, ets_timer_init and the SDK timer ISR in guest code.
    if let Some(start) = symbol("call_user_start_local") {
        let timer = symbol("ets_timer_init").context("missing ets_timer_init")?;
        let user = symbol("user_init").context("missing user_init")?;
        cpu.entry_hooks.push((
            start,
            Arc::new(move |cpu, _| {
                rom::call(cpu, timer, rom::BOOT_STEP);
                Ok(())
            }),
        ));
        cpu.entry_hooks.push((
            rom::BOOT_STEP,
            Arc::new(move |cpu, bus| {
                if rom::rd(bus, rom::BOOT_STEP_WORD)? == 0 {
                    rom::wr(bus, rom::BOOT_STEP_WORD, 1)?;
                    rom::call(cpu, user, rom::BOOT_STEP);
                } else {
                    let cb = rom::rd(bus, rom::INIT_DONE_CB)?;
                    if cb != 0 {
                        rom::call(cpu, cb, rom::ets::ETS_RUN);
                    } else {
                        cpu.pc = rom::ets::ETS_RUN;
                    }
                }
                Ok(())
            }),
        ));
        if let Some(addr) = symbol("system_init_done_cb") {
            cpu.entry_hooks.push((
                addr,
                Arc::new(|cpu, bus| {
                    rom::wr(bus, rom::INIT_DONE_CB, rom::arg(cpu, 2))?;
                    rom::ret(cpu, 0);
                    Ok(())
                }),
            ));
        }
        if let Some(addr) = symbol("__disableWiFiAtBootTime") {
            cpu.entry_hooks.push((
                addr,
                Arc::new(|cpu, _| {
                    rom::ret(cpu, 0);
                    Ok(())
                }),
            ));
        }
    }
    reset.enter(&mut cpu, &mut bus, false)?;
    // EspClass::restart calls system_restart then esp_suspend. The SDK
    // normally waits for Wi-Fi teardown before system_restart_local/core.
    // End the current task immediately and re-enter through app_entry.
    if let Some(addr) = symbol("system_restart") {
        cpu.entry_hooks
            .push((addr, Arc::new(move |cpu, bus| reset.enter(cpu, bus, true))));
    }
    Ok((bus, cpu))
}
