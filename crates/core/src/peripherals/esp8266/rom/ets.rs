// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

//! ROM kernel: XTOS exception/interrupt dispatch, the ETS task scheduler and
//! the console routines.
//!
//! **Exceptions.** The SDK's `_UserExceptionVector_1` saves a2..a4 at
//! `a1 - 256 + 20..28` and jumps through `_xtos_exc_handler_table[EXCCAUSE]`.
//! Cause 4 (level-1 interrupt) lands in [`xtos_l1int_handler`], which saves the
//! rest of the frame (`struct __exception_frame`: epc 0, ps 4, sar 8, a0 16,
//! a2..a15 20..72, cause 76), then calls each pending, enabled level-1 line's
//! handler as `handler(arg, frame)` with `PS.INTLEVEL = 1`, clearing edge and
//! software lines through `INTCLEAR` first, and returns through RFE. Other
//! causes go to the C handler `_xtos_set_exception_handler` registered, as
//! `handler(frame, cause)`, or stop the run as an unhandled exception.
//!
//! **Tasks.** `ets_task(fn, prio, queue, qlen)`, `ets_post(prio, sig, par)` and
//! `ets_run()` keep the NONOS-SDK cooperative scheduler: the highest priority
//! with a queued event runs `fn(&event)` to completion and returns into
//! `ets_run`; with nothing queued the core executes `waiti 0`, so time moves
//! only through interrupts (FRC2 `os_timer` alarms, the UART).
//!
//! Calls into firmware return to a continuation entry in the ROM page
//! (`L1INT_NEXT`, `PRINT_NEXT`), whose state is in ROM DRAM.

use super::console::*;
use super::*;
use crate::cpu::xtensa_regs::Ps;
use crate::cpu::xtensa_sr::{EPC1, EXCCAUSE, INTCLEAR, INTENABLE, INTERRUPT, SAR};
use crate::SimulationError;

pub const XTOS_L1INT_HANDLER: u32 = 0x4000_048C;
pub const XTOS_C_WRAPPER_HANDLER: u32 = 0x4000_0598;
pub const XTOS_UNHANDLED_EXCEPTION: u32 = 0x4000_DC44;
pub const XTOS_RETURN_FROM_EXC: u32 = 0x4000_DC54;
pub const ETS_RUN: u32 = 0x4000_0E04;
/// The ROM's own putc1 driver (`ets_install_uart_printf` installs it).
pub const ETS_UART_PUTC1: u32 = 0x4000_1DCC;

/// PS while a ROM-dispatched handler runs: `UM | INTLEVEL=1`, EXCM clear.
const PS_HANDLER: u32 = 0x21;
/// PS of a task: `UM`, all interrupts open.
const PS_TASK: u32 = 0x20;
/// Software interrupt line (`XCHAL_INTTYPE_MASK_SOFTWARE`).
const SOFTWARE_LINES: u32 = 0x80;
const FRAME_SIZE: u32 = 256;
const FRAME_PENDING: u32 = 80;

pub(super) const ETS_EXPORTS: &[(u32, RomThunkFn)] = &[
    (XTOS_L1INT_HANDLER, xtos_l1int_handler),
    (L1INT_NEXT, xtos_l1int_next),
    (XTOS_C_WRAPPER_HANDLER, xtos_c_wrapper_handler),
    (XTOS_RETURN_FROM_EXC, xtos_return_from_exc),
    (XTOS_UNHANDLED_EXCEPTION, xtos_unhandled_exception),
    (0x4000_0454, xtos_set_exception_handler),
    (0x4000_0F88, ets_isr_attach),
    (0x4000_BD28, ets_isr_attach), // _xtos_set_interrupt_handler_arg
    (0x4000_BD70, xtos_set_interrupt_handler),
    (0x4000_0F98, ets_isr_mask),
    (0x4000_BDA4, ets_isr_mask), // _xtos_ints_off
    (0x4000_0FA8, ets_isr_unmask),
    (0x4000_BD84, ets_isr_unmask), // _xtos_ints_on
    (0x4000_0F74, ets_intr_lock),
    (0x4000_0F80, ets_intr_unlock),
    (0x4000_DBFC, rt::xtos_set_intlevel),
    (0x4000_056C, rt::xtos_restore_intlevel),
    (0x4000_0DD0, ets_task),
    (0x4000_0E24, ets_post),
    (ETS_RUN, ets_run),
    (0x4000_0DC0, ets_set_idle_cb),
    (0x4000_2F04, ets_update_cpu_frequency),
    (0x4000_2F0C, ets_get_cpu_frequency),
    (0x4000_3B30, uart_tx_one_char),
    (0x4000_2BE8, uart_tx_one_char), // ets_putc
    (ETS_UART_PUTC1, uart_tx_one_char),
    (0x4000_1DA0, ets_write_char),
    (0x4000_242C, ets_install_putc1),
    (0x4000_2438, ets_install_uart_printf),
    (0x4000_24CC, ets_printf),
    (0x4000_1F00, ets_vprintf),
    (PRINT_NEXT, print_next),
    (0x4000_3B8C, uart_rx_one_char),
    (0x4000_3B64, uart_rx_one_char_block),
];

// ── XTOS ─────────────────────────────────────────────────────────────────────

fn save_frame(cpu: &XtensaLx7, bus: &mut dyn Bus, frame: u32) -> SimResult<()> {
    wr(bus, frame, cpu.sr.read(EPC1))?;
    wr(bus, frame + 4, cpu.ps.as_raw())?;
    wr(bus, frame + 8, cpu.sr.read(SAR))?;
    wr(bus, frame + 16, arg(cpu, 0))?;
    for r in 5..16u8 {
        wr(bus, frame + 20 + (u32::from(r) - 2) * 4, arg(cpu, r))?;
    }
    wr(bus, frame + 76, cpu.sr.read(EXCCAUSE))
}

/// Restore the frame and return from the exception (RFE: PC = EPC1, EXCM 0).
fn restore_and_rfe(cpu: &mut XtensaLx7, bus: &mut dyn Bus, frame: u32) -> SimResult<()> {
    let epc = rd(bus, frame)?;
    let ps = rd(bus, frame + 4)?;
    cpu.sr.write(SAR, rd(bus, frame + 8)?);
    cpu.regs.write_logical(0, rd(bus, frame + 16)?);
    for r in 2..16u8 {
        let v = rd(bus, frame + 20 + (u32::from(r) - 2) * 4)?;
        cpu.regs.write_logical(r, v);
    }
    cpu.regs.write_logical(1, frame + FRAME_SIZE);
    cpu.sr.write(EPC1, epc);
    let mut ps = Ps::from_raw(ps);
    ps.set_excm(false);
    cpu.ps = ps;
    cpu.pc = epc;
    Ok(())
}

/// Level-1 lines pending at the core: latched `INTERRUPT` bits plus level
/// lines from the bus, masked by `INTENABLE`.
fn pending_level1(cpu: &XtensaLx7, bus: &mut dyn Bus) -> u32 {
    let level_lines = bus.pending_cpu_irqs(0) & !cpu.profile.edge_irq_mask;
    let level1 = (0..32u32)
        .filter(|&b| cpu.profile.irq_levels[b as usize] == 1)
        .fold(0u32, |m, b| m | (1 << b));
    (cpu.sr.read(INTERRUPT) | level_lines) & cpu.sr.read(INTENABLE) & level1
}

/// `_xtos_l1int_handler`: save the frame, snapshot the pending lines and
/// start dispatching them.
fn xtos_l1int_handler(cpu: &mut XtensaLx7, bus: &mut dyn Bus) -> SimResult<()> {
    let frame = arg(cpu, 1);
    save_frame(cpu, bus, frame)?;
    let pending = pending_level1(cpu, bus);
    wr(bus, frame + FRAME_PENDING, pending)?;
    xtos_l1int_next(cpu, bus)
}

/// Call the next pending line's handler, or return from the interrupt.
fn xtos_l1int_next(cpu: &mut XtensaLx7, bus: &mut dyn Bus) -> SimResult<()> {
    let frame = arg(cpu, 1);
    let mut remaining = rd(bus, frame + FRAME_PENDING)?;
    while remaining != 0 {
        let line = remaining.trailing_zeros();
        remaining &= !(1 << line);
        wr(bus, frame + FRAME_PENDING, remaining)?;
        if (1 << line) & (cpu.profile.edge_irq_mask | SOFTWARE_LINES) != 0 {
            cpu.sr.write(INTCLEAR, 1 << line);
        }
        let handler = rd(bus, INT_TABLE + line * 8)?;
        if handler != 0 {
            let handler_arg = rd(bus, INT_TABLE + line * 8 + 4)?;
            cpu.regs.write_logical(2, handler_arg);
            cpu.regs.write_logical(3, frame);
            cpu.ps = Ps::from_raw(PS_HANDLER);
            call(cpu, handler, L1INT_NEXT);
            return Ok(());
        }
    }
    restore_and_rfe(cpu, bus, frame)
}

/// `_xtos_c_wrapper_handler`: run the C handler for EXCCAUSE.
fn xtos_c_wrapper_handler(cpu: &mut XtensaLx7, bus: &mut dyn Bus) -> SimResult<()> {
    let frame = arg(cpu, 1);
    save_frame(cpu, bus, frame)?;
    let cause = cpu.sr.read(EXCCAUSE) & 63;
    let handler = rd(bus, C_HANDLER_TABLE + cause * 4)?;
    if handler == 0 {
        return xtos_unhandled_exception(cpu, bus);
    }
    cpu.regs.write_logical(2, frame);
    cpu.regs.write_logical(3, cause);
    cpu.ps = Ps::from_raw(PS_HANDLER);
    call(cpu, handler, XTOS_RETURN_FROM_EXC);
    Ok(())
}

/// `_xtos_return_from_exc`: a C handler returned; resume at the frame's EPC.
fn xtos_return_from_exc(cpu: &mut XtensaLx7, bus: &mut dyn Bus) -> SimResult<()> {
    let frame = arg(cpu, 1);
    restore_and_rfe(cpu, bus, frame)
}

/// `_xtos_unhandled_exception`: the ROM parks the core; the model stops the
/// run with the cause and the faulting PC.
fn xtos_unhandled_exception(cpu: &mut XtensaLx7, _bus: &mut dyn Bus) -> SimResult<()> {
    Err(SimulationError::ExceptionRaised {
        cause: cpu.sr.read(EXCCAUSE) as u8,
        pc: cpu.sr.read(EPC1),
    })
}

/// Fill `_xtos_exc_handler_table` the way the ROM leaves it at reset.
pub(crate) fn seed_exception_table(bus: &mut dyn Bus) -> SimResult<()> {
    for cause in 0..64u32 {
        let entry = if cause == 4 {
            XTOS_L1INT_HANDLER
        } else {
            XTOS_UNHANDLED_EXCEPTION
        };
        wr(bus, EXC_TABLE + cause * 4, entry)?;
    }
    Ok(())
}

/// `_xtos_set_exception_handler(cause, fn) -> old`.
fn xtos_set_exception_handler(cpu: &mut XtensaLx7, bus: &mut dyn Bus) -> SimResult<()> {
    let (cause, handler) = (arg(cpu, 2) & 63, arg(cpu, 3));
    let old = rd(bus, C_HANDLER_TABLE + cause * 4)?;
    wr(bus, C_HANDLER_TABLE + cause * 4, handler)?;
    if cause != 4 {
        let entry = if handler != 0 {
            XTOS_C_WRAPPER_HANDLER
        } else {
            XTOS_UNHANDLED_EXCEPTION
        };
        wr(bus, EXC_TABLE + cause * 4, entry)?;
    }
    ret(cpu, old);
    Ok(())
}

/// `ets_isr_attach(inum, fn, arg)` / `_xtos_set_interrupt_handler_arg`.
fn ets_isr_attach(cpu: &mut XtensaLx7, bus: &mut dyn Bus) -> SimResult<()> {
    let line = arg(cpu, 2) & 15;
    let old = rd(bus, INT_TABLE + line * 8)?;
    wr(bus, INT_TABLE + line * 8, arg(cpu, 3))?;
    wr(bus, INT_TABLE + line * 8 + 4, arg(cpu, 4))?;
    ret(cpu, old);
    Ok(())
}

/// `_xtos_set_interrupt_handler(inum, fn)`: the handler gets its line number.
fn xtos_set_interrupt_handler(cpu: &mut XtensaLx7, bus: &mut dyn Bus) -> SimResult<()> {
    cpu.regs.write_logical(4, arg(cpu, 2) & 15);
    ets_isr_attach(cpu, bus)
}

fn ets_isr_mask(cpu: &mut XtensaLx7, _bus: &mut dyn Bus) -> SimResult<()> {
    let old = cpu.sr.read(INTENABLE);
    cpu.sr.write(INTENABLE, old & !arg(cpu, 2));
    ret(cpu, old);
    Ok(())
}

fn ets_isr_unmask(cpu: &mut XtensaLx7, _bus: &mut dyn Bus) -> SimResult<()> {
    let old = cpu.sr.read(INTENABLE);
    cpu.sr.write(INTENABLE, old | arg(cpu, 2));
    ret(cpu, old);
    Ok(())
}

/// ROM `ets_intr_lock`: `rsil 3`.
fn ets_intr_lock(cpu: &mut XtensaLx7, _bus: &mut dyn Bus) -> SimResult<()> {
    let old = cpu.ps.as_raw();
    cpu.ps.set_intlevel(3);
    ret(cpu, old);
    Ok(())
}

/// ROM `ets_intr_unlock`: `rsil 0`.
fn ets_intr_unlock(cpu: &mut XtensaLx7, _bus: &mut dyn Bus) -> SimResult<()> {
    cpu.ps.set_intlevel(0);
    ret(cpu, 0);
    Ok(())
}

// ── ETS tasks ────────────────────────────────────────────────────────────────

fn task_slot(prio: u32) -> u32 {
    TASK_TABLE + (prio & 31) * TASK_STRIDE
}

/// `ets_task(fn, prio, queue, qlen)`.
fn ets_task(cpu: &mut XtensaLx7, bus: &mut dyn Bus) -> SimResult<()> {
    let slot = task_slot(arg(cpu, 3));
    wr(bus, slot, arg(cpu, 2))?;
    wr(bus, slot + 4, arg(cpu, 4))?;
    wr(bus, slot + 8, arg(cpu, 5))?;
    wr(bus, slot + 12, 0)?;
    wr(bus, slot + 16, 0)?;
    ret(cpu, 0);
    Ok(())
}

/// `ets_post(prio, sig, par) -> 0 ok / 1 full or no task`.
fn ets_post(cpu: &mut XtensaLx7, bus: &mut dyn Bus) -> SimResult<()> {
    let slot = task_slot(arg(cpu, 2) & 0xFF);
    let (task, queue, qlen) = (rd(bus, slot)?, rd(bus, slot + 4)?, rd(bus, slot + 8)?);
    let (head, count) = (rd(bus, slot + 12)?, rd(bus, slot + 16)?);
    if task == 0 || qlen == 0 || count >= qlen {
        ret(cpu, 1);
        return Ok(());
    }
    let at = queue + ((head + count) % qlen) * 8;
    wr(bus, at, arg(cpu, 3))?;
    wr(bus, at + 4, arg(cpu, 4))?;
    wr(bus, slot + 16, count + 1)?;
    ret(cpu, 0);
    Ok(())
}

/// `ets_run()`: dispatch the highest-priority queued event, or wait.
fn ets_run(cpu: &mut XtensaLx7, bus: &mut dyn Bus) -> SimResult<()> {
    for prio in (0..32u32).rev() {
        let slot = task_slot(prio);
        let count = rd(bus, slot + 16)?;
        let task = rd(bus, slot)?;
        if count == 0 || task == 0 {
            continue;
        }
        let (queue, qlen, head) = (rd(bus, slot + 4)?, rd(bus, slot + 8)?, rd(bus, slot + 12)?);
        let at = queue + head * 8;
        let sig = rd(bus, at)?;
        let par = rd(bus, at + 4)?;
        wr(bus, EVENT_SCRATCH, sig)?;
        wr(bus, EVENT_SCRATCH + 4, par)?;
        wr(bus, slot + 12, (head + 1) % qlen.max(1))?;
        wr(bus, slot + 16, count - 1)?;
        cpu.ps = Ps::from_raw(PS_TASK);
        cpu.regs.write_logical(2, EVENT_SCRATCH);
        call(cpu, task, ETS_RUN);
        return Ok(());
    }
    // Nothing to run: `waiti 0`, then back here once an interrupt returns.
    call(cpu, IDLE_STUB, ETS_RUN);
    Ok(())
}

fn ets_set_idle_cb(cpu: &mut XtensaLx7, bus: &mut dyn Bus) -> SimResult<()> {
    wr(bus, IDLE_CB, arg(cpu, 2))?;
    wr(bus, IDLE_CB + 4, arg(cpu, 3))?;
    ret(cpu, 0);
    Ok(())
}

fn ets_update_cpu_frequency(cpu: &mut XtensaLx7, bus: &mut dyn Bus) -> SimResult<()> {
    wr(bus, CPU_MHZ, arg(cpu, 2))?;
    ret(cpu, 0);
    Ok(())
}

fn ets_get_cpu_frequency(cpu: &mut XtensaLx7, bus: &mut dyn Bus) -> SimResult<()> {
    let mhz = rd(bus, CPU_MHZ)?;
    ret(cpu, mhz);
    Ok(())
}
