// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

//! ESP8266 mask ROM (`0x4000_0000`, 64 KiB) as a [`RomThunkBank`].
//!
//! CHEAT(THUNK-ROM, module): the ESP8266 boot ROM is not shipped; real: silicon executes the proprietary 64 KiB Espressif mask ROM at 0x4000_0000 for ets_*/SPI*/UART ROM calls. Each ROM
//! entry an unmodified Arduino-ESP8266 / NONOS-SDK image calls is a Rust
//! routine at the address `eagle.rom.addr.v6.ld` gives it (see FIDELITY.md
//! §A). Every routine keeps its state where the real ROM keeps it — in the
//! ROM's own DRAM (`0x3FFF_C000..`) — never in host memory, so a software
//! reset that clears that RAM clears the routine state with it.
//!
//! Where the ROM routine's job is time or hardware, the replacement does the
//! same work on the modelled hardware instead of returning success:
//!
//! * `ets_delay_us` is real Xtensa code (a `CCOUNT` poll), so
//!   `delayMicroseconds()` costs simulated time.
//! * `SPIRead` / `SPIWrite` / `SPIEraseSector` program the SPI0 flash
//!   controller's command registers, as the ROM does.
//! * The console routines push bytes into the UART FIFO and, when it is full,
//!   leave the PC on themselves so the call blocks until the FIFO drains.
//!
//! Submodules: [`ets`] — exception/interrupt dispatch, the ETS task scheduler
//! and the console. See [`crate::boot::esp8266_arduino`] for the SDK handoff.

mod console;
pub mod ets;

use crate::cpu::xtensa_lx7::XtensaLx7;
use crate::peripherals::esp_xtensa_common::rom_thunks::{self as rt, RomThunkBank, RomThunkFn};
use crate::{Bus, SimResult};

/// Mask ROM size (64 KiB; base comes from system/chip wiring).
pub const ROM_SIZE: u32 = 0x1_0000;

// ── ROM DRAM layout (`0x3FFF_C000..`) ───────────────────────────────────────
/// `_xtos_exc_handler_table`: 64 handler addresses, one per EXCCAUSE. The SDK's
/// `_UserExceptionVector_1` jumps through it.
pub const EXC_TABLE: u32 = 0x3FFF_C000;
/// `_xtos_c_handler_table`: C handlers set by `_xtos_set_exception_handler`.
pub const C_HANDLER_TABLE: u32 = 0x3FFF_C100;
/// Interrupt handlers by CPU line: `{handler, arg}` x 16.
pub const INT_TABLE: u32 = 0x3FFF_C200;
/// ETS tasks by priority: `{fn, queue, qlen, head, count}` x 32.
pub const TASK_TABLE: u32 = 0x3FFF_C280;
pub const TASK_STRIDE: u32 = 20;
/// The event handed to the running task.
pub const EVENT_SCRATCH: u32 = 0x3FFF_C500;
/// Scalar ROM state words.
pub const INIT_DONE_CB: u32 = 0x3FFF_C508;
pub const BOOT_STEP_WORD: u32 = 0x3FFF_C50C;
pub const CPU_MHZ: u32 = 0x3FFF_C510;
pub const IDLE_CB: u32 = 0x3FFF_C514;
pub const PUTC1: u32 = 0x3FFF_C51C;
pub const UART_SELECT: u32 = 0x3FFF_C520;
/// Console engine: `{len, idx, ret, sink}` then a 256-byte line buffer.
pub const PRINT_STATE: u32 = 0x3FFF_C530;
pub const PRINT_BUF: u32 = 0x3FFF_C540;
pub const PRINT_BUF_LEN: u32 = 256;
/// Everything below this is ROM working RAM a reset re-initialises; the boot
/// parameters above it survive a software reset.
pub const ROM_RAM_END: u32 = 0x3FFF_C640;
/// `flashchip`: pointer to the ROM's `SpiFlashChip`, which follows it.
pub const FLASHCHIP_PTR: u32 = 0x3FFF_C714;
pub const FLASHCHIP: u32 = 0x3FFF_C718;
/// System-wired peripheral addresses (above `ROM_RAM_END`, survive software reset).
const ROM_GPIO_CELL: u32 = FLASHCHIP + 24;
const ROM_SPI0_CELL: u32 = FLASHCHIP + 28;

// ── ROM entry points that are not ROM exports ───────────────────────────────
// Continuations: a ROM routine that calls into firmware returns here. They sit
// in a ROM page no export uses.
pub const L1INT_NEXT: u32 = 0x4000_FF00;
pub const PRINT_NEXT: u32 = 0x4000_FF10;
pub const BOOT_STEP: u32 = 0x4000_FF20;
/// `waiti 0; ret.n` — the ETS idle wait (real code, see [`IDLE_CODE`]).
pub const IDLE_STUB: u32 = 0x4000_FF80;

// ── Real code preloaded into the bank ───────────────────────────────────────
/// `ets_delay_us(us)`, assembled with `xtensa-lx106-elf-as`:
/// ```text
/// lit:  .word CPU_MHZ           ; at 0x40002EC8
///       l32r   a3, lit          ; 31 ff ff
///       l32i   a3, a3, 0        ; 32 23 00
///       mull   a2, a2, a3       ; 30 22 82   cycles = us * MHz
///       rsr    a4, ccount       ; 40 ea 03
/// 1:    rsr    a5, ccount       ; 50 ea 03
///       sub    a5, a5, a4       ; 40 55 c0
///       bltu   a5, a2, 1b       ; 27 35 f6
///       ret.n                   ; 0d f0
/// ```
pub const ETS_DELAY_US: u32 = 0x4000_2ECC;
const ETS_DELAY_US_CODE: [u8; 23] = [
    0x31, 0xff, 0xff, 0x32, 0x23, 0x00, 0x30, 0x22, 0x82, 0x40, 0xea, 0x03, 0x50, 0xea, 0x03, 0x40,
    0x55, 0xc0, 0x27, 0x35, 0xf6, 0x0d, 0xf0,
];
/// `waiti 0` (00 70 00), `ret.n` (0d f0).
pub const IDLE_CODE: [u8; 5] = [0x00, 0x70, 0x00, 0x0d, 0xf0];

// ── Small accessors shared by the submodules ────────────────────────────────
/// CALL0 argument `n` (a2 = first). LX106 has no windows, so CALLINC is 0.
#[inline]
pub(crate) fn arg(cpu: &XtensaLx7, n: u8) -> u32 {
    cpu.regs.read_logical(n)
}

#[inline]
pub(crate) fn ret(cpu: &mut XtensaLx7, value: u32) {
    RomThunkBank::return_with(cpu, value);
}

#[inline]
pub(crate) fn rd(bus: &mut dyn Bus, addr: u32) -> SimResult<u32> {
    bus.read_u32(u64::from(addr))
}

#[inline]
pub(crate) fn wr(bus: &mut dyn Bus, addr: u32, value: u32) -> SimResult<()> {
    bus.write_u32(u64::from(addr), value)
}

/// Transfer control to firmware function `target` as a CALL0 callee that
/// returns to `ret_to`.
#[inline]
pub(crate) fn call(cpu: &mut XtensaLx7, target: u32, ret_to: u32) {
    cpu.regs.write_logical(0, ret_to);
    cpu.pc = target;
}

/// Populate the ROM-owned DRAM cells after initial wiring or an ELF reload.
pub(crate) fn seed_data(bus: &mut dyn Bus, mhz: u32, size: usize) -> SimResult<()> {
    ets::seed_exception_table(bus)?;
    wr(bus, CPU_MHZ, mhz)?;
    wr(bus, FLASHCHIP_PTR, FLASHCHIP)?;
    for (i, word) in [
        super::flash::jedec_id_for(size),
        size as u32,
        65536,
        4096,
        256,
        0xffff,
    ]
    .into_iter()
    .enumerate()
    {
        wr(bus, FLASHCHIP + 4 * i as u32, word)?;
    }
    Ok(())
}

/// Store the system-wired GPIO and SPI0 bases so ROM thunks address the same
/// MMIO windows as the chip/system wiring without duplicating base addresses.
pub(crate) fn seed_peripheral_bases(
    bus: &mut dyn Bus,
    gpio_base: u32,
    spi0_base: u32,
) -> SimResult<()> {
    wr(bus, ROM_GPIO_CELL, gpio_base)?;
    wr(bus, ROM_SPI0_CELL, spi0_base)
}

/// Build the ROM bank with every routine registered.
pub fn build_rom_bank(rom_base: u32) -> RomThunkBank {
    let mut bank = RomThunkBank::new(rom_base, ROM_SIZE);
    for &(addr, thunk) in ROM_EXPORTS.iter().chain(ets::ETS_EXPORTS) {
        bank.register(addr, thunk);
    }
    // Real code: `ets_delay_us` with its literal, and the idle wait.
    bank.preload_bytes(ETS_DELAY_US - 4, &CPU_MHZ.to_le_bytes());
    bank.preload_bytes(ETS_DELAY_US, &ETS_DELAY_US_CODE);
    bank.preload_bytes(IDLE_STUB, &IDLE_CODE);
    bank
}

/// libc / libgcc / flash / GPIO / UART exports (`eagle.rom.addr.v6.ld`).
const ROM_EXPORTS: &[(u32, RomThunkFn)] = &[
    // libc and their `ets_` twins.
    (0x4000_DF48, rt::rom_memcpy),
    (0x4000_18B4, rt::rom_memcpy),
    (0x4000_E04C, rt::rom_memmove),
    (0x4000_18C4, rt::rom_memmove),
    (0x4000_E190, rt::rom_memset),
    (0x4000_18A4, rt::rom_memset),
    (0x4000_DEA8, rt::rom_memcmp),
    (0x4000_18D4, rt::rom_memcmp),
    (0x4000_BF4C, rt::rom_strlen),
    (0x4000_2AC8, rt::rom_strlen),
    (0x4000_BDC8, rt::rom_strcmp),
    (0x4000_2AA8, rt::rom_strcmp),
    (0x4000_BFA8, rt::rom_strncmp),
    (0x4000_2AB8, rt::rom_strncmp),
    (0x4000_BEC8, rt::rom_strcpy),
    (0x4000_2A88, rt::rom_strcpy),
    (0x4000_C0A0, rt::rom_strncpy),
    (0x4000_2A98, rt::rom_strncpy),
    (0x4000_E1E0, rom_strstr),
    (0x4000_2AD8, rom_strstr),
    (0x4000_DE84, rom_bzero),
    (0x4000_2AE8, rom_bzero),
    // libgcc integer helpers.
    (0x4000_0650, rom_muldi3),
    (0x4000_DCF0, rom_umulsidi3),
    (0x4000_DC88, rom_divsi3),
    (0x4000_E21C, rom_udivsi3),
    (0x4000_E268, rom_umodsi3),
    (0x4000_CE60, rt::rom_divdi3),
    (0x4000_D310, rt::rom_udivdi3),
    (0x4000_D770, rt::rom_umoddi3),
    // libgcc soft-float.
    (0x4000_C180, rt::rom_addsf3),
    (0x4000_C268, rt::rom_subsf3),
    (0x4000_C3DC, rt::rom_mulsf3),
    (0x4000_C4C4, rt::rom_fixunssfsi),
    (0x4000_E2A4, rt::rom_floatunsisf),
    (0x4000_E2AC, rt::rom_floatsisf),
    (0x4000_C538, rt::rom_adddf3),
    (0x4000_C688, rt::rom_subdf3),
    (0x4000_C8F0, rt::rom_muldf3),
    (0x4000_CB94, rt::rom_divdf3),
    (0x4000_CCB8, rt::rom_fixdfsi),
    (0x4000_CD00, rt::rom_fixunsdfsi),
    (0x4000_CD5C, rt::rom_truncdfsf2),
    (0x4000_CDFC, rt::rom_extendsfdf2),
    (0x4000_E2E8, rt::rom_floatunsidf),
    (0x4000_E2F0, rt::rom_floatsidf),
    // MD5 (Updater / ESP.getSketchMD5).
    (0x4000_9818, rt::rom_md5_init),
    (0x4000_9834, rt::rom_md5_update),
    (0x4000_9900, rt::rom_md5_final),
    // SPI flash through the SPI0 controller.
    (0x4000_4B1C, spi_read),
    (0x4000_4A4C, spi_write),
    (0x4000_4A00, spi_erase_sector),
    (0x4000_43C8, rt::nop_return_zero), // SPI_read_status
    (0x4000_4400, rt::nop_return_zero), // SPI_write_status
    (0x4000_443C, rt::nop_return_zero), // SPI_write_enable
    (0x4000_448C, rt::nop_return_zero), // Wait_SPI_Idle: commands complete on write
    (0x4000_44C0, rt::nop_return_zero), // Enable_QMode
    (0x4000_4678, rt::nop_return_zero), // Cache_Read_Enable: XIP is always mapped
    (0x4000_47F0, rt::nop_return_zero), // Cache_Read_Disable
    // GPIO helpers over the GPIO registers.
    (0x4000_4CD0, gpio_output_set),
    (0x4000_4CF0, gpio_input_get),
    // UART configuration.
    (0x4000_39D8, rom_uart_div_modify),
    (0x4000_38A4, uart_buff_switch),
    (0x4000_3924, rt::nop_return_zero), // uart_baudrate_detect
    (0x4000_383C, rt::nop_return_zero), // uartAttach
    (0x4000_3A14, rt::nop_return_zero), // Uart_Init
    (0x4000_25E0, rtc_get_reset_reason),
];

const SPI0_CMD_READ: u32 = 1 << 31;
const SPI0_CMD_WREN: u32 = 1 << 30;
const SPI0_CMD_PP: u32 = 1 << 25;
const SPI0_CMD_SE: u32 = 1 << 24;
/// `SpiFlashChip.chip_size`.
const FLASHCHIP_SIZE: u32 = FLASHCHIP + 4;

fn flash_size(bus: &mut dyn Bus) -> SimResult<u32> {
    rd(bus, FLASHCHIP_SIZE)
}

fn spi0_base(bus: &mut dyn Bus) -> SimResult<u32> {
    rd(bus, ROM_SPI0_CELL)
}

fn gpio_base(bus: &mut dyn Bus) -> SimResult<u32> {
    rd(bus, ROM_GPIO_CELL)
}

fn spi0_command(bus: &mut dyn Bus, addr: u32, len: u32, cmd: u32) -> SimResult<()> {
    let base = spi0_base(bus)?;
    wr(bus, base + 0x04, (addr & 0x00FF_FFFF) | (len << 24))?;
    wr(bus, base, cmd)
}

/// `SPIRead(src_addr, dst, len) -> SpiFlashOpResult`: READ commands of up to
/// 64 bytes, copied out of `SPI0W0..15`.
fn spi_read(cpu: &mut XtensaLx7, bus: &mut dyn Bus) -> SimResult<()> {
    let (src, dst, len) = (arg(cpu, 2), arg(cpu, 3), arg(cpu, 4));
    if u64::from(src) + u64::from(len) > u64::from(flash_size(bus)?) {
        ret(cpu, 1);
        return Ok(());
    }
    let spi0 = spi0_base(bus)?;
    let mut done = 0;
    while done < len {
        let n = (len - done).min(64);
        spi0_command(bus, src + done, n, SPI0_CMD_READ)?;
        for i in 0..n {
            let word = rd(bus, spi0 + 0x40 + (i / 4) * 4)?;
            bus.write_u8(
                u64::from(dst.wrapping_add(done + i)),
                (word >> ((i % 4) * 8)) as u8,
            )?;
        }
        done += n;
    }
    ret(cpu, 0);
    Ok(())
}

/// `SPIWrite(dst_addr, src, len)`: WREN + page program, chunks of 64 bytes
/// that never cross a 256-byte page.
fn spi_write(cpu: &mut XtensaLx7, bus: &mut dyn Bus) -> SimResult<()> {
    let (dst, src, len) = (arg(cpu, 2), arg(cpu, 3), arg(cpu, 4));
    if u64::from(dst) + u64::from(len) > u64::from(flash_size(bus)?) {
        ret(cpu, 1);
        return Ok(());
    }
    let spi0 = spi0_base(bus)?;
    let mut done = 0;
    while done < len {
        let addr = dst + done;
        let page_left = 256 - (addr % 256);
        let n = (len - done).min(64).min(page_left);
        for w in 0..16u32 {
            let mut word = [0xFFu8; 4];
            for (k, b) in word.iter_mut().enumerate() {
                let i = w * 4 + k as u32;
                if i < n {
                    *b = bus.read_u8(u64::from(src.wrapping_add(done + i)))?;
                }
            }
            wr(bus, spi0 + 0x40 + w * 4, u32::from_le_bytes(word))?;
        }
        wr(bus, spi0, SPI0_CMD_WREN)?;
        spi0_command(bus, addr, n, SPI0_CMD_PP)?;
        done += n;
    }
    ret(cpu, 0);
    Ok(())
}

/// `SPIEraseSector(sector)`: WREN + 4 KiB sector erase.
fn spi_erase_sector(cpu: &mut XtensaLx7, bus: &mut dyn Bus) -> SimResult<()> {
    let sector = arg(cpu, 2);
    if sector >= flash_size(bus)? / super::FLASH_SECTOR_SIZE as u32 {
        ret(cpu, 1);
        return Ok(());
    }
    let spi0 = spi0_base(bus)?;
    wr(bus, spi0, SPI0_CMD_WREN)?;
    spi0_command(
        bus,
        sector * super::FLASH_SECTOR_SIZE as u32,
        0,
        SPI0_CMD_SE,
    )?;
    ret(cpu, 0);
    Ok(())
}

/// `gpio_output_set(set, clear, enable, disable)` over GPOS/GPOC/GPES/GPEC.
fn gpio_output_set(cpu: &mut XtensaLx7, bus: &mut dyn Bus) -> SimResult<()> {
    let gpio = gpio_base(bus)?;
    wr(bus, gpio + 0x04, arg(cpu, 2))?;
    wr(bus, gpio + 0x08, arg(cpu, 3))?;
    wr(bus, gpio + 0x10, arg(cpu, 4))?;
    wr(bus, gpio + 0x14, arg(cpu, 5))?;
    ret(cpu, 0);
    Ok(())
}

/// `gpio_input_get()` reads GPI.
fn gpio_input_get(cpu: &mut XtensaLx7, bus: &mut dyn Bus) -> SimResult<()> {
    let gpio = gpio_base(bus)?;
    let v = rd(bus, gpio + 0x18)?;
    ret(cpu, v);
    Ok(())
}

/// UART `n` register base (UART1 is `0xF00` above UART0).
pub(crate) fn uart_base(n: u32) -> u32 {
    0x6000_0000 + 0xF00 * (n & 1)
}

/// `rom_uart_div_modify(uart_no, div)` writes CLKDIV.
fn rom_uart_div_modify(cpu: &mut XtensaLx7, bus: &mut dyn Bus) -> SimResult<()> {
    wr(bus, uart_base(arg(cpu, 2)) + 0x14, arg(cpu, 3))?;
    ret(cpu, 0);
    Ok(())
}

/// `uart_buff_switch(n)` selects the UART `ets_putc` prints on.
fn uart_buff_switch(cpu: &mut XtensaLx7, bus: &mut dyn Bus) -> SimResult<()> {
    wr(bus, UART_SELECT, arg(cpu, 2) & 1)?;
    ret(cpu, 0);
    Ok(())
}

/// `rtc_get_reset_reason()`: 1 = power-on, the only reset the model's RTC
/// sees (a software reset never reaches the RTC reset logic).
fn rtc_get_reset_reason(cpu: &mut XtensaLx7, _bus: &mut dyn Bus) -> SimResult<()> {
    ret(cpu, 1);
    Ok(())
}

/// `bzero(p, n)`.
fn rom_bzero(cpu: &mut XtensaLx7, bus: &mut dyn Bus) -> SimResult<()> {
    let (p, n) = (arg(cpu, 2), arg(cpu, 3));
    for i in 0..n {
        bus.write_u8(u64::from(p.wrapping_add(i)), 0)?;
    }
    ret(cpu, 0);
    Ok(())
}

/// `strstr(hay, needle)`.
fn rom_strstr(cpu: &mut XtensaLx7, bus: &mut dyn Bus) -> SimResult<()> {
    let (hay, needle) = (arg(cpu, 2), arg(cpu, 3));
    let read_str = |bus: &mut dyn Bus, p: u32| -> SimResult<Vec<u8>> {
        let mut out = Vec::new();
        while out.len() < 1 << 16 {
            match bus.read_u8(u64::from(p.wrapping_add(out.len() as u32)))? {
                0 => break,
                b => out.push(b),
            }
        }
        Ok(out)
    };
    let h = read_str(bus, hay)?;
    let n = read_str(bus, needle)?;
    let found = if n.is_empty() {
        Some(0)
    } else {
        h.windows(n.len()).position(|w| w == n.as_slice())
    };
    ret(cpu, found.map_or(0, |i| hay.wrapping_add(i as u32)));
    Ok(())
}

fn ret_u64(cpu: &mut XtensaLx7, v: u64) {
    ret(cpu, v as u32);
    cpu.regs.write_logical(3, (v >> 32) as u32);
}

fn arg_u64(cpu: &XtensaLx7, lo: u8) -> u64 {
    u64::from(arg(cpu, lo)) | (u64::from(arg(cpu, lo + 1)) << 32)
}

/// `__muldi3(a, b)` — 64-bit multiply (low 64 bits).
fn rom_muldi3(cpu: &mut XtensaLx7, _bus: &mut dyn Bus) -> SimResult<()> {
    let v = arg_u64(cpu, 2).wrapping_mul(arg_u64(cpu, 4));
    ret_u64(cpu, v);
    Ok(())
}

/// `__umulsidi3(a, b)` — 32x32 → 64 unsigned multiply.
fn rom_umulsidi3(cpu: &mut XtensaLx7, _bus: &mut dyn Bus) -> SimResult<()> {
    let v = u64::from(arg(cpu, 2)) * u64::from(arg(cpu, 3));
    ret_u64(cpu, v);
    Ok(())
}

/// `__divsi3(a, b)`. Division by zero returns 0 (libgcc's result is
/// undefined; the ROM's loop returns 0 as well).
fn rom_divsi3(cpu: &mut XtensaLx7, _bus: &mut dyn Bus) -> SimResult<()> {
    let (a, b) = (arg(cpu, 2) as i32, arg(cpu, 3) as i32);
    ret(cpu, if b == 0 { 0 } else { a.wrapping_div(b) as u32 });
    Ok(())
}

/// `__udivsi3(a, b)`.
fn rom_udivsi3(cpu: &mut XtensaLx7, _bus: &mut dyn Bus) -> SimResult<()> {
    let (a, b) = (arg(cpu, 2), arg(cpu, 3));
    ret(cpu, a.checked_div(b).unwrap_or(0));
    Ok(())
}

/// `__umodsi3(a, b)`.
fn rom_umodsi3(cpu: &mut XtensaLx7, _bus: &mut dyn Bus) -> SimResult<()> {
    let (a, b) = (arg(cpu, 2), arg(cpu, 3));
    ret(cpu, a.checked_rem(b).unwrap_or(a));
    Ok(())
}
