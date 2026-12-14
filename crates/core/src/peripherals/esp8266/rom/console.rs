// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

use super::ets::ETS_UART_PUTC1;
use super::*;

// ── Console ──────────────────────────────────────────────────────────────────

/// Push `c` into the selected UART's TX FIFO; `false` when it is full.
pub(super) fn uart_push(bus: &mut dyn Bus, c: u8) -> SimResult<bool> {
    let base = uart_base(rd(bus, UART_SELECT)?);
    let tx_count = (rd(bus, base + 0x1C)? >> 16) & 0xFF;
    if tx_count >= 126 {
        return Ok(false);
    }
    wr(bus, base, u32::from(c))?;
    Ok(true)
}

/// `uart_tx_one_char(c)` / `ets_putc` / `ets_uart_putc1`. Blocks (the PC
/// stays here) while the FIFO is full, as the ROM's poll does.
pub(super) fn uart_tx_one_char(cpu: &mut XtensaLx7, bus: &mut dyn Bus) -> SimResult<()> {
    if uart_push(bus, arg(cpu, 2) as u8)? {
        ret(cpu, 0);
    }
    Ok(())
}

pub(super) fn ets_install_putc1(cpu: &mut XtensaLx7, bus: &mut dyn Bus) -> SimResult<()> {
    wr(bus, PUTC1, arg(cpu, 2))?;
    ret(cpu, 0);
    Ok(())
}

pub(super) fn ets_install_uart_printf(cpu: &mut XtensaLx7, bus: &mut dyn Bus) -> SimResult<()> {
    wr(bus, PUTC1, ETS_UART_PUTC1)?;
    ret(cpu, ETS_UART_PUTC1);
    Ok(())
}

/// Start printing `text` through `sink` (0 or the ROM driver: the UART).
pub(super) fn print_start(
    cpu: &mut XtensaLx7,
    bus: &mut dyn Bus,
    text: &[u8],
    sink: u32,
) -> SimResult<()> {
    let n = text.len().min(PRINT_BUF_LEN as usize);
    for (i, b) in text[..n].iter().enumerate() {
        bus.write_u8(u64::from(PRINT_BUF) + i as u64, *b)?;
    }
    wr(bus, PRINT_STATE, n as u32)?;
    wr(bus, PRINT_STATE + 4, 0)?;
    wr(bus, PRINT_STATE + 8, arg(cpu, 0))?;
    wr(bus, PRINT_STATE + 12, sink)?;
    print_next(cpu, bus)
}

/// Emit the next byte(s) of the print in progress.
pub(super) fn print_next(cpu: &mut XtensaLx7, bus: &mut dyn Bus) -> SimResult<()> {
    let (len, ret_to, sink) = (
        rd(bus, PRINT_STATE)?,
        rd(bus, PRINT_STATE + 8)?,
        rd(bus, PRINT_STATE + 12)?,
    );
    let mut idx = rd(bus, PRINT_STATE + 4)?;
    while idx < len {
        let c = bus.read_u8(u64::from(PRINT_BUF + idx))?;
        if sink == 0 || sink == ETS_UART_PUTC1 {
            if !uart_push(bus, c)? {
                // FIFO full: come back here and retry next step.
                wr(bus, PRINT_STATE + 4, idx)?;
                cpu.pc = PRINT_NEXT;
                return Ok(());
            }
            idx += 1;
        } else {
            wr(bus, PRINT_STATE + 4, idx + 1)?;
            cpu.regs.write_logical(2, u32::from(c));
            call(cpu, sink, PRINT_NEXT);
            return Ok(());
        }
    }
    wr(bus, PRINT_STATE + 4, idx)?;
    cpu.regs.write_logical(2, len);
    cpu.pc = ret_to;
    Ok(())
}

/// `ets_write_char(c)`: one byte through the installed putc1.
pub(super) fn ets_write_char(cpu: &mut XtensaLx7, bus: &mut dyn Bus) -> SimResult<()> {
    let sink = rd(bus, PUTC1)?;
    let c = [arg(cpu, 2) as u8];
    print_start(cpu, bus, &c, sink)
}

/// `ets_printf(fmt, ...)`: varargs in a3..a7, then the caller's stack.
pub(super) fn ets_printf(cpu: &mut XtensaLx7, bus: &mut dyn Bus) -> SimResult<()> {
    let fmt = arg(cpu, 2);
    let sp = arg(cpu, 1);
    let mut word = 1u32;
    let regs: Vec<u32> = (2..8).map(|r| arg(cpu, r)).collect();
    let mut next = |bus: &mut dyn Bus, wide: bool| -> SimResult<u64> {
        if wide {
            word = (word + 1) & !1;
        }
        let mut take = |bus: &mut dyn Bus| -> SimResult<u32> {
            let w = word;
            word += 1;
            if w < 6 {
                Ok(regs[w as usize])
            } else {
                rd(bus, sp + (w - 6) * 4)
            }
        };
        if wide {
            let lo = take(bus)?;
            Ok(u64::from(lo) | (u64::from(take(bus)?) << 32))
        } else {
            Ok(u64::from(take(bus)?))
        }
    };
    let text = format(bus, fmt, &mut next)?;
    let sink = rd(bus, PUTC1)?;
    print_start(cpu, bus, &text, sink)
}

/// `ets_vprintf(putc, fmt, va_list)`: the Xtensa `va_list` is
/// `{__va_stk, __va_reg, __va_ndx}`, passed by value in a4..a6.
pub(super) fn ets_vprintf(cpu: &mut XtensaLx7, bus: &mut dyn Bus) -> SimResult<()> {
    let (putc, fmt) = (arg(cpu, 2), arg(cpu, 3));
    let (stk, reg, mut ndx) = (arg(cpu, 4), arg(cpu, 5), arg(cpu, 6));
    let mut next = |bus: &mut dyn Bus, wide: bool| -> SimResult<u64> {
        let size = if wide { 8 } else { 4 };
        let orig = ndx;
        if wide {
            ndx = (ndx + 7) & !7;
        }
        ndx += size;
        let at = if ndx <= 24 {
            reg + ndx - size
        } else {
            if orig <= 24 {
                ndx = 32 + size;
            }
            stk + ndx - size
        };
        let lo = rd(bus, at)?;
        Ok(if wide {
            u64::from(lo) | (u64::from(rd(bus, at + 4)?) << 32)
        } else {
            u64::from(lo)
        })
    };
    let text = format(bus, fmt, &mut next)?;
    print_start(cpu, bus, &text, putc)
}

type NextArg<'a> = dyn FnMut(&mut dyn Bus, bool) -> SimResult<u64> + 'a;

pub(super) fn read_cstr(bus: &mut dyn Bus, p: u32, max: usize) -> SimResult<Vec<u8>> {
    let mut out = Vec::new();
    while out.len() < max {
        match bus.read_u8(u64::from(p.wrapping_add(out.len() as u32)))? {
            0 => break,
            b => out.push(b),
        }
    }
    Ok(out)
}

/// The ROM printf subset: `%[-0][width][.prec][l|ll](d i u x X c s p %)`.
pub(super) fn format(bus: &mut dyn Bus, fmt: u32, next: &mut NextArg<'_>) -> SimResult<Vec<u8>> {
    let f = read_cstr(bus, fmt, 1024)?;
    let mut out = Vec::new();
    let mut i = 0;
    while i < f.len() && out.len() < PRINT_BUF_LEN as usize {
        if f[i] != b'%' {
            out.push(f[i]);
            i += 1;
            continue;
        }
        i += 1;
        let (mut left, mut zero, mut width, mut prec, mut longs) = (false, false, 0usize, None, 0);
        while i < f.len() && matches!(f[i], b'-' | b'0') {
            left |= f[i] == b'-';
            zero |= f[i] == b'0';
            i += 1;
        }
        while i < f.len() && f[i].is_ascii_digit() {
            width = (width * 10 + usize::from(f[i] - b'0')).min(PRINT_BUF_LEN as usize);
            i += 1;
        }
        if i < f.len() && f[i] == b'.' {
            i += 1;
            let mut p = 0usize;
            while i < f.len() && f[i].is_ascii_digit() {
                p = (p * 10 + usize::from(f[i] - b'0')).min(PRINT_BUF_LEN as usize);
                i += 1;
            }
            prec = Some(p);
        }
        while i < f.len() && f[i] == b'l' {
            longs += 1;
            i += 1;
        }
        let Some(&conv) = f.get(i) else { break };
        i += 1;
        let wide = longs >= 2;
        let body: Vec<u8> = match conv {
            b'd' | b'i' => {
                let v = next(bus, wide)?;
                let v = if wide {
                    v as i64
                } else {
                    i64::from(v as u32 as i32)
                };
                v.to_string().into_bytes()
            }
            b'u' => next(bus, wide)?.to_string().into_bytes(),
            b'x' => format!("{:x}", next(bus, wide)?).into_bytes(),
            b'X' => format!("{:X}", next(bus, wide)?).into_bytes(),
            b'p' => format!("0x{:08x}", next(bus, false)?).into_bytes(),
            b'c' => vec![next(bus, false)? as u8],
            b's' => {
                let p = next(bus, false)? as u32;
                read_cstr(bus, p, prec.unwrap_or(PRINT_BUF_LEN as usize))?
            }
            b'%' => vec![b'%'],
            other => vec![b'%', other],
        };
        let pad = width.saturating_sub(body.len());
        let fill = if zero && !left && conv != b's' {
            b'0'
        } else {
            b' '
        };
        if !left {
            out.extend(std::iter::repeat_n(fill, pad));
        }
        out.extend_from_slice(&body);
        if left {
            out.extend(std::iter::repeat_n(b' ', pad));
        }
    }
    Ok(out)
}

/// `uart_rx_one_char(&c) -> 0 ok / 1 empty` (UART0).
pub(super) fn uart_rx_one_char(cpu: &mut XtensaLx7, bus: &mut dyn Bus) -> SimResult<()> {
    let base = uart_base(0);
    if rd(bus, base + 0x1C)? & 0xFF == 0 {
        ret(cpu, 1);
        return Ok(());
    }
    let c = rd(bus, base)? as u8;
    bus.write_u8(u64::from(arg(cpu, 2)), c)?;
    ret(cpu, 0);
    Ok(())
}

/// `uart_rx_one_char_block() -> c`: blocks until UART0 has a byte.
pub(super) fn uart_rx_one_char_block(cpu: &mut XtensaLx7, bus: &mut dyn Bus) -> SimResult<()> {
    let base = uart_base(0);
    if rd(bus, base + 0x1C)? & 0xFF != 0 {
        let c = rd(bus, base)? & 0xFF;
        ret(cpu, c);
    }
    Ok(())
}
