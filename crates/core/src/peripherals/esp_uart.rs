// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

//! Espressif UART controller — full digital twin, shared by the SoC families
//! that carry this IP.
//!
//! Chip-neutral on purpose: ESP32-S3, C3, C5, C6, H2, and P4 families expose
//! compatible UART FIFO/register heads. Family differences such as interrupt
//! source, CPU clock, UART source clock, and console routing are constructor
//! arguments, never a branch in the register model.
//!
//! Models the real controller's TX/RX FIFOs (occupancy + baud-rate shifting),
//! FIFO-reset pulses, and the full interrupt set (latched edge bits + live
//! level bits, W1C INT_CLR). Register layout (ESP32-S3 TRM §26 / ESP32-C3 TRM
//! §UART, `soc/uart_reg.h`), at `DR_REG_UART{,1,2}_BASE` = `0x6000_0000` /
//! `0x6001_0000` / `0x6002_E000` (S3; the C3 has the first two):
//!
//! | offset | reg     | behavior                                              |
//! |--------|---------|-------------------------------------------------------|
//! | 0x00   | FIFO    | W: push TX byte. R: pop one RX byte (read consumes).  |
//! | 0x04   | INT_RAW | sticky edge bits | live RXFIFO_FULL/TXFIFO_EMPTY      |
//! | 0x08   | INT_ST  | INT_RAW & INT_ENA                                     |
//! | 0x0C   | INT_ENA | enable mask                                           |
//! | 0x10   | INT_CLR | W1C — clears the latched (edge) raw bits              |
//! | 0x14   | CLKDIV  | clkdiv[11:0] → baud = sclk / clkdiv                   |
//! | 0x18   | RX_FILT | glitch filter threshold                               |
//! | 0x1C   | STATUS  | RXFIFO_CNT[9:0], TXFIFO_CNT[25:16] — live occupancy   |
//! | 0x20   | CONF0   | RXFIFO_RST(b17) / TXFIFO_RST(b18) flush the FIFOs;    |
//! |        |         | LOOPBACK(b14, C6 map b12) feeds TX into the RX FIFO   |
//! | 0x24   | CONF1   | RXFIFO_FULL_THRHD[9:0], TXFIFO_EMPTY_THRHD[19:10]     |
//! | 0x80   | ID      | REG_UPDATE(b31) self-clears (S3/C3/C2 map only)       |
//!
//! ## FIFOs + baud timing
//!
//! A 128-entry (`SOC_UART_FIFO_LEN`) TX FIFO: a write enqueues a byte,
//! `STATUS.TXFIFO_CNT` reflects true occupancy, and the transmitter shifts one
//! 10-bit frame out every ~`10 * clkdiv` UART-source-clock cycles (scaled to
//! the CPU tick rate — 1 sim tick ≈ 1 CPU cycle, as the systimer assumes). The
//! byte is emitted to the sink/stdout when it shifts out, not when written.
//! Writing a full TX FIFO drops the byte (no flow control). The RX FIFO is fed
//! by `push_rx`; a FIFO read pops one byte (the hardware read side-effect),
//! using interior mutability since `Peripheral::read` takes `&self`. Pushing a
//! full RX FIFO latches `RXFIFO_OVF`.
//!
//! ## Interrupts (`uart_ll.h` bit positions)
//!
//! * Level (recomputed each read from FIFO state, not latched):
//!   `TXFIFO_EMPTY`(b1) while `TXFIFO_CNT < TXFIFO_EMPTY_THRHD`;
//!   `RXFIFO_FULL`(b0) while `RXFIFO_CNT >= RXFIFO_FULL_THRHD`.
//! * Latched edge (set on the event, cleared W1C via INT_CLR):
//!   `TX_DONE`(b14) when the FIFO empties; `RXFIFO_OVF`(b4) on RX overflow;
//!   `RXFIFO_TOUT`(b8) when RX data is waiting.
//!
//! `tick()` emits the UART interrupt-matrix source the instance was built with
//! (S3: UART0=27/1=28/2=29; C3: UART0=21/1=22) while `INT_ST != 0`; the bus
//! routes it through the per-core interrupt matrix like the systimer tick.
//! Self-contained type, distinct from the STM32 `Uart` — mapping an Espressif
//! UART onto that STM32 layout puts the FIFO write on a status register and
//! drops the TX interrupt entirely, which deadlocks ESP-IDF's blocking
//! `uart_tx_all()` on any write longer than the FIFO.
//!
//! HW-verified (JTAG): after the same firmware runs, UART0 CLKDIV/CONF0/CONF1
//! read back byte-identical to real ESP32-S3 silicon. The C3 shares the IP but
//! its config-register reset values are not separately silicon-pinned.

use crate::peripherals::pad_lines::PadLines;
use crate::peripherals::uart::{LINE_RX, LINE_TX, UART_LINES};
use crate::peripherals::uart_waveform::{UartFraming, UartNarrator};
use crate::peripherals::wave_plan::NarrationFit;
use crate::{CycleClock, Peripheral, PeripheralTickResult, SimResult};

const UART_WAKE_TOKEN: u32 = 1;
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::io::{self, Write};
use std::sync::{Arc, Mutex};

const OFF_FIFO: u64 = 0x00;
const OFF_INT_RAW: u64 = 0x04;
const OFF_INT_ST: u64 = 0x08;
const OFF_INT_ENA: u64 = 0x0C;
const OFF_INT_CLR: u64 = 0x10;
const OFF_CLKDIV: u64 = 0x14;
const OFF_RX_FILT: u64 = 0x18;
const OFF_STATUS: u64 = 0x1C;
const OFF_CONF0: u64 = 0x20;
const OFF_CONF1: u64 = 0x24;
// Read-only status registers (constant reset value, writes ignored).
const OFF_LOWPULSE: u64 = 0x28;
const OFF_HIGHPULSE: u64 = 0x2C;
const OFF_RXD_CNT: u64 = 0x30;
const OFF_FLOW_CONF: u64 = 0x34;
const OFF_SLEEP_CONF: u64 = 0x38;
const OFF_SWFC_CONF0: u64 = 0x3C;
const OFF_SWFC_CONF1: u64 = 0x40;
const OFF_TXBRK_CONF: u64 = 0x44;
const OFF_IDLE_CONF: u64 = 0x48;
const OFF_RS485_CONF: u64 = 0x4C;
const OFF_AT_CMD_PRECNT: u64 = 0x50;
const OFF_AT_CMD_POSTCNT: u64 = 0x54;
const OFF_AT_CMD_GAPTOUT: u64 = 0x58;
const OFF_AT_CMD_CHAR: u64 = 0x5C;
const OFF_MEM_CONF: u64 = 0x60;
const OFF_MEM_TX_STATUS: u64 = 0x64;
const OFF_MEM_RX_STATUS: u64 = 0x68;
const OFF_FSM_STATUS: u64 = 0x6C;
const OFF_POSPULSE: u64 = 0x70;
const OFF_NEGPULSE: u64 = 0x74;
const OFF_CLK_CONF: u64 = 0x78;
const OFF_DATE: u64 = 0x7C;
const OFF_ID: u64 = 0x80;

// INT_RAW / INT_ENA / INT_ST bit positions (`uart_ll.h`).
const INT_RXFIFO_FULL: u32 = 1 << 0;
const INT_TXFIFO_EMPTY: u32 = 1 << 1;
const INT_RXFIFO_OVF: u32 = 1 << 4;
const INT_RXFIFO_TOUT: u32 = 1 << 8;
const INT_TX_DONE: u32 = 1 << 14;
/// Live (non-latched) interrupt conditions, recomputed from FIFO state.
#[allow(dead_code)] // documents the live-IRQ mask; not yet read by the twin
const LEVEL_BITS: u32 = INT_RXFIFO_FULL | INT_TXFIFO_EMPTY;

// CONF0 FIFO-reset bits.
const CONF0_RXFIFO_RST: u32 = 1 << 17;
const CONF0_TXFIFO_RST: u32 = 1 << 18;
// CONF0.LOOPBACK: bit 14 in the S3/C3/C2 map, bit 12 in the C6 map (PAC
// crates esp32s3/esp32c3/esp32c2 `uart0::conf0` vs esp32c6 `uart0::conf0`).
const CONF0_LOOPBACK: u32 = 1 << 14;
const CONF0_LOOPBACK_C6: u32 = 1 << 12;

/// ID.REG_UPDATE (S3/C3/C2): software writes 1 to move the configuration into
/// the UART core clock domain and hardware clears it when the sync is done.
/// esp-hal `Uart::new` spins on it. The C6 map keeps this bit in a separate
/// register at 0x98, outside [`RegFile`], which already reads 0.
const ID_REG_UPDATE: u32 = 1 << 31;

/// STATUS static bits: TXD/RXD/DSR/CTS idle-high line states (bits 29..28..27..26 and
/// the reserved/always-1 bits that read back as 0xE000C000 on idle silicon).
const STATUS_IDLE_BITS: u32 = 0xE000_C000;

/// Hardware TX/RX FIFO depth (`SOC_UART_FIFO_LEN`). Same on the ESP32-S3 and
/// the ESP32-C3 — both carry this UART IP.
const FIFO_LEN: usize = 128;
/// UART source clock (APB) — scale baud timing into ticks.
const UART_SCLK_HZ: u64 = 80_000_000;
/// Default CPU/tick clock (ESP32-S3). The ESP32-C3 runs its core at 160 MHz, so
/// that family passes its own rate via [`EspUart::new_with_cpu_clock`];
/// otherwise every byte would take 1.5× too long to shift out.
const CPU_CLOCK_HZ: u64 = 240_000_000;

/// Bit periods one 10-bit 8N1 character occupies — the divisor between
/// [`EspUart::cycles_per_byte`] (which paces the shift register) and the bit
/// period the narration is drawn at. Named rather than inlined so the two can
/// never disagree about what "one character" means; it is `frame_bits()` of
/// [`UartFraming::default`], asserted against it in the tests below.
const FRAME_BITS: u64 = 10;

/// Characters a narration may hold before it is published anyway, compressed.
///
/// Unreachable in the common case — this model shifts bytes out at the real
/// baud rate, so a flush follows each drain and holds at most the handful of
/// characters one elapsed window completed. It exists for the pathological
/// caller that drives `tick()` with no cycle axis at all (the GDMA UART-TX
/// descriptor tests), where `now` never moves and a held burst could otherwise
/// grow without bound. Mirrors `peripherals::uart::WIRE_BURST_CAP`.
const WIRE_BURST_CAP: usize = 256;

// SVD reset values for config registers.
const RESET_CLKDIV: u32 = 0x0000_02B6; // 694 decimal
const RESET_RX_FILT: u32 = 0x0000_0008;
const RESET_CONF0: u32 = 0x1000_001C;
const RESET_CONF1: u32 = 0x0001_8060;
const RESET_FLOW_CONF: u32 = 0x0000_0000;
const RESET_SLEEP_CONF: u32 = 0x0000_00F0;
const RESET_SWFC_CONF0: u32 = 0x0000_4CE0;
const RESET_SWFC_CONF1: u32 = 0x0000_4400;
const RESET_TXBRK_CONF: u32 = 0x0000_000A;
const RESET_IDLE_CONF: u32 = 0x0004_0100;
const RESET_RS485_CONF: u32 = 0x0000_0000;
const RESET_AT_CMD_PRECNT: u32 = 0x0000_0901;
const RESET_AT_CMD_POSTCNT: u32 = 0x0000_0901;
const RESET_AT_CMD_GAPTOUT: u32 = 0x0000_000B;
const RESET_AT_CMD_CHAR: u32 = 0x0000_032B;
const RESET_MEM_CONF: u32 = 0x0014_0012;
const RESET_CLK_CONF: u32 = 0x0370_1000;
const RESET_DATE: u32 = 0x0200_8270;
const RESET_ID: u32 = 0x4000_0500; // HW-validated

// SVD write masks for config registers (reserved/RO bits don't store data).
const MASK_CLKDIV: u32 = 0x00F0_0FFF;
const MASK_RX_FILT: u32 = 0x0000_01FF;
const MASK_CONF0: u32 = 0x1FFF_FFFF;
const MASK_CONF1: u32 = 0x00FF_FFFF;
const MASK_FLOW_CONF: u32 = 0x0000_003F;
const MASK_SLEEP_CONF: u32 = 0x0000_03FF;
const MASK_SWFC_CONF0: u32 = 0x0003_FFFF;
const MASK_SWFC_CONF1: u32 = 0x0003_FFFF;
const MASK_TXBRK_CONF: u32 = 0x0000_00FF;
const MASK_IDLE_CONF: u32 = 0x000F_FFFF;
const MASK_RS485_CONF: u32 = 0x0000_03FF;
const MASK_AT_CMD_PRECNT: u32 = 0x0000_FFFF;
const MASK_AT_CMD_POSTCNT: u32 = 0x0000_FFFF;
const MASK_AT_CMD_GAPTOUT: u32 = 0x0000_FFFF;
const MASK_AT_CMD_CHAR: u32 = 0x0000_FFFF;
const MASK_MEM_CONF: u32 = 0x1FFF_FFFE;
const MASK_CLK_CONF: u32 = 0x0FFF_FFFF;
const MASK_DATE: u32 = 0xFFFF_FFFF;
const MASK_ID: u32 = 0xFFFF_FFFF;

// SVD reset values for read-only status registers (return constant; writes ignored).
const RESET_LOWPULSE: u32 = 0x0000_0FFF;
const RESET_HIGHPULSE: u32 = 0x0000_0FFF;
const RESET_RXD_CNT: u32 = 0x0000_0000;
const RESET_MEM_TX_STATUS: u32 = 0x0000_0000;
const RESET_MEM_RX_STATUS: u32 = 0x0010_0200;
const RESET_FSM_STATUS: u32 = 0x0000_0000;
const RESET_POSPULSE: u32 = 0x0000_0FFF;
const RESET_NEGPULSE: u32 = 0x0000_0FFF;

/// Config registers that are simple masked storage: (offset, reset, mask).
/// Written with mask applied; read back stored value. Includes CONF0/CONF1/CLKDIV
/// (already in ROUND_TRIP before) and all newly-modeled config registers.
const CONFIG_REGS: &[(u64, u32, u32)] = &[
    (OFF_CLKDIV, RESET_CLKDIV, MASK_CLKDIV),
    (OFF_RX_FILT, RESET_RX_FILT, MASK_RX_FILT),
    (OFF_CONF0, RESET_CONF0, MASK_CONF0),
    (OFF_CONF1, RESET_CONF1, MASK_CONF1),
    (OFF_FLOW_CONF, RESET_FLOW_CONF, MASK_FLOW_CONF),
    (OFF_SLEEP_CONF, RESET_SLEEP_CONF, MASK_SLEEP_CONF),
    (OFF_SWFC_CONF0, RESET_SWFC_CONF0, MASK_SWFC_CONF0),
    (OFF_SWFC_CONF1, RESET_SWFC_CONF1, MASK_SWFC_CONF1),
    (OFF_TXBRK_CONF, RESET_TXBRK_CONF, MASK_TXBRK_CONF),
    (OFF_IDLE_CONF, RESET_IDLE_CONF, MASK_IDLE_CONF),
    (OFF_RS485_CONF, RESET_RS485_CONF, MASK_RS485_CONF),
    (OFF_AT_CMD_PRECNT, RESET_AT_CMD_PRECNT, MASK_AT_CMD_PRECNT),
    (
        OFF_AT_CMD_POSTCNT,
        RESET_AT_CMD_POSTCNT,
        MASK_AT_CMD_POSTCNT,
    ),
    (
        OFF_AT_CMD_GAPTOUT,
        RESET_AT_CMD_GAPTOUT,
        MASK_AT_CMD_GAPTOUT,
    ),
    (OFF_AT_CMD_CHAR, RESET_AT_CMD_CHAR, MASK_AT_CMD_CHAR),
    (OFF_MEM_CONF, RESET_MEM_CONF, MASK_MEM_CONF),
    (OFF_CLK_CONF, RESET_CLK_CONF, MASK_CLK_CONF),
    (OFF_DATE, RESET_DATE, MASK_DATE),
    (OFF_ID, RESET_ID, MASK_ID),
    // INT_ENA — kept here (previously in ROUND_TRIP).
    (OFF_INT_ENA, 0x0000_0000, 0x0001_FFFF),
];

/// Read-only status registers: return constant reset value; writes are ignored.
const READONLY_REGS: &[(u64, u32)] = &[
    (OFF_LOWPULSE, RESET_LOWPULSE),
    (OFF_HIGHPULSE, RESET_HIGHPULSE),
    (OFF_RXD_CNT, RESET_RXD_CNT),
    (OFF_MEM_TX_STATUS, RESET_MEM_TX_STATUS),
    (OFF_MEM_RX_STATUS, RESET_MEM_RX_STATUS),
    (OFF_FSM_STATUS, RESET_FSM_STATUS),
    (OFF_POSPULSE, RESET_POSPULSE),
    (OFF_NEGPULSE, RESET_NEGPULSE),
];

/// Word slots in the config-register file: offsets `0x00 ..= OFF_ID` (0x80),
/// one `u32` each. `CONFIG_REGS` must stay inside this window — the unit test
/// `every_config_reg_offset_has_a_slot` fails loudly if a register is ever
/// added past it, rather than letting the write be dropped silently.
const REG_WORDS: usize = (OFF_ID as usize / 4) + 1;

/// Flat config-register file indexed by word offset (`off / 4`).
///
/// Was a `HashMap<u64, u32>`. Every tick, `int_raw()` → `txfifo_empty_thrhd()`
/// → `reg(OFF_CONF1)` SipHashed a `u64` just to read a constant threshold;
/// that chain was ~7.6% of a profiled ESP32-C3 rom-boot run. Semantics are
/// preserved exactly: the file is zero-initialised, so a slot that was never
/// written reads 0 — the `unwrap_or(0)` the map lookup used to supply — and an
/// unaligned or out-of-window offset also reads 0 (the map would simply have
/// missed).
struct RegFile([u32; REG_WORDS]);

impl Default for RegFile {
    fn default() -> Self {
        Self([0; REG_WORDS])
    }
}

impl RegFile {
    /// Word offset → slot, or `None` for unaligned / out-of-window offsets
    /// (which read as 0 and swallow writes, exactly as the map did).
    #[inline]
    fn slot(off: u64) -> Option<usize> {
        if off & 3 != 0 {
            return None;
        }
        let i = (off >> 2) as usize;
        (i < REG_WORDS).then_some(i)
    }

    #[inline]
    fn get(&self, off: u64) -> u32 {
        match Self::slot(off) {
            Some(i) => self.0[i],
            None => 0,
        }
    }

    #[inline]
    fn set(&mut self, off: u64, value: u32) {
        if let Some(i) = Self::slot(off) {
            self.0[i] = value;
        }
    }
}

#[derive(Default)]
pub struct EspUart {
    sink: Option<Arc<Mutex<Vec<u8>>>>,
    /// Set instead of `sink` when this UART shares one console stream with
    /// USB-Serial-JTAG (see [`crate::console::ConsoleMerge`]).
    merge: Option<(Arc<crate::console::ConsoleMerge>, usize)>,
    echo_stdout: bool,
    /// The machine's ONE bus trace and this instance's name in it. Handed over
    /// at registration by `Peripheral::attach_bus_trace`; private until then so
    /// a bare `EspUart::new` still records somewhere. See
    /// [`crate::bus::bus_trace`].
    trace: crate::bus::bus_trace::BusTrace,
    trace_name: String,
    /// Interrupt-matrix source ID (UART0=27, UART1=28, UART2=29).
    source_id: u32,
    /// Config register storage: keyed by word offset, stores masked value.
    regs: RegFile,
    /// TX FIFO (≤ FIFO_LEN); shifts out at the baud rate.
    tx_fifo: VecDeque<u8>,
    /// RX FIFO; a FIFO read pops one byte (read side-effect → interior mut).
    rx_fifo: RefCell<VecDeque<u8>>,
    /// Latched edge interrupt bits (TX_DONE, RXFIFO_OVF, RXFIFO_TOUT …).
    int_raw_sticky: Cell<u32>,
    /// Sub-byte remainder of the baud-rate drain, in CYCLES rather than tick
    /// calls. Both drive paths feed it real elapsed time — the legacy walk via
    /// `tick_elapsed(interval)`, the scheduler via [`EspUart::advance_to`] —
    /// so the baud rate does not move with `peripheral_tick_interval` and the
    /// two paths agree on when each byte leaves.
    drain_accum: u64,
    /// Absolute cycle the scheduler path has drained up to, set when the TX
    /// FIFO goes non-empty. `None` on the walk path and on a clockless bus,
    /// which measure elapsed time from `tick_elapsed` instead.
    drain_anchor: Option<u64>,
    /// True while TX bytes are in flight (so emptying is a TX_DONE edge).
    tx_active: bool,
    /// Bus-published cycle clock (walk-free).
    clock: Option<CycleClock>,
    /// True while a TX-drain event is armed on the scheduler.
    scheduled: bool,
    /// Core clock this instance is paced against (S3 = 240 MHz, C3 = 160 MHz).
    /// 0 only via `Default`, which no bus path uses; `cycles_per_byte` clamps.
    cpu_clock_hz: u64,
    /// UART source clock. Most existing constructors use 80 MHz; ESP32-P4
    /// uses a 90 MHz APB clock.
    uart_sclk_hz: u64,
    /// Source frequency per `CLK_CONF.SCLK_SEL` value (bits [21:20]), for a
    /// SoC whose UART selects its function clock there (C3: 1 = APB 80 MHz,
    /// 2 = RC_FAST, 3 = XTAL 40 MHz). `None` keeps the fixed `uart_sclk_hz`.
    sclk_sel_hz: Option<[u64; 4]>,
    /// Set by the first firmware write to `CLK_CONF`. Until then the pacing
    /// keeps `uart_sclk_hz`, the clock a fast boot assumes the ROM set up.
    clk_conf_programmed: bool,
    /// ESP32-C6 UART register tail: `UART_FSM_STATUS` lives at 0x70 (C3 had
    /// `POSPULSE` there). ROM `uart_tx_wait_idle` polls `ST_UTX_OUT` in bits
    /// [7:4] and spins forever if the C3 POSPULSE reset (0xFFF) is returned.
    c6_reg_map: bool,
    /// Externally-fed RX queue, shared with `attach_uart_rx_source[_named]`.
    /// Bytes pushed here are moved into the RX FIFO on the next access — the
    /// same injection mechanism the generic `Uart` exposes, so a declarative
    /// `uart_injections:` entry (or interactive serial input) reaches this twin.
    rx_source: Arc<Mutex<VecDeque<u8>>>,
    /// Whether [`Self::rx_buffer`] has ever handed the RX queue to an external
    /// producer. Ordinary UARTs never expose it, so their very frequent status
    /// polls can skip locking an Arc<Mutex<empty queue>> altogether. This is
    /// monotonic: once exposed we keep checking forever, which also preserves
    /// bytes queued immediately before the final external handle is dropped.
    rx_source_exposed: Cell<bool>,
    /// Peers bound to this UART (an inter-chip cross-link endpoint, a modelled
    /// serial device). Empty on every ordinary instance, and every path that
    /// touches it is guarded on non-empty, so an unlinked UART behaves exactly
    /// as it did before this existed.
    attached_streams: Vec<Box<dyn crate::peripherals::uart::UartStreamDevice>>,
    /// Wire levels published to matrix-routed TX pads, so a logic analyzer
    /// clipped to `U0TXD` measures a serial waveform instead of the GPIO output
    /// latch. `None` — the common case, no lab routed the pad — costs one
    /// branch per shifted byte and publishes nothing.
    lines: Option<Arc<PadLines>>,
    /// Characters that have LEFT the shift register but are not yet painted.
    /// Non-empty only between a drain and the flush that follows it in the same
    /// call, or while the flush had no cycles to draw in.
    wire_chars: Vec<u8>,
    /// Cycle the last narration ran to — the floor the next one may not reach
    /// back past, or two bursts splice into characters neither one sent.
    wave_cursor: u64,
}

impl std::fmt::Debug for EspUart {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "EspUart(src={}, tx={}, rx={}, echo={})",
            self.source_id,
            self.tx_fifo.len(),
            self.rx_fifo.borrow().len(),
            self.echo_stdout,
        )
    }
}

impl EspUart {
    /// A UART instance. `echo_stdout` true routes shifted-out TX to the host
    /// console (use for UART0, the typical ESP-IDF/Arduino `Serial`); false
    /// keeps it capture-only. `source_id` is the intr-matrix source (27/28/29).
    pub fn new(echo_stdout: bool, source_id: u32) -> Self {
        Self::new_with_cpu_clock(echo_stdout, source_id, CPU_CLOCK_HZ)
    }

    /// Same as [`EspUart::new`], but paced against an explicit core clock.
    /// The ESP32-C3 carries the identical UART IP at 160 MHz, so it builds its
    /// instances through here (see `peripherals::esp32c3::uart`).
    pub fn new_with_cpu_clock(echo_stdout: bool, source_id: u32, cpu_clock_hz: u64) -> Self {
        let mut regs = RegFile::default();
        for &(off, reset, _mask) in CONFIG_REGS {
            regs.set(off, reset);
        }
        Self {
            sink: None,
            merge: None,
            attached_streams: Vec::new(),
            trace: crate::bus::bus_trace::BusTrace::new(),
            trace_name: String::new(),
            echo_stdout,
            source_id,
            regs,
            tx_fifo: VecDeque::new(),
            rx_fifo: RefCell::new(VecDeque::new()),
            int_raw_sticky: Cell::new(0),
            drain_accum: 0,
            drain_anchor: None,
            tx_active: false,

            clock: None,
            scheduled: false,
            cpu_clock_hz,
            uart_sclk_hz: UART_SCLK_HZ,
            sclk_sel_hz: None,
            clk_conf_programmed: false,
            c6_reg_map: false,
            rx_source: Arc::new(Mutex::new(VecDeque::new())),
            rx_source_exposed: Cell::new(false),
            lines: None,
            wire_chars: Vec::new(),
            wave_cursor: 0,
        }
    }

    /// The shared pad-line cell for this UART's TX/RX pair, created on first use
    /// at bus wiring time. A serial line idles HIGH (mark) in both directions,
    /// so a start bit is always a falling edge.
    ///
    /// ⚠️ Creating the cell is what turns narration ON. Resolve the GPIO port
    /// FIRST, as `SystemBus::wire_esp32c3_uart_pads` does: a controller that
    /// owns a cell no route reaches still buffers and narrates on every
    /// transmitted byte, into a wire nothing reads.
    pub(crate) fn pad_lines_arc(&mut self) -> Arc<PadLines> {
        self.lines
            .get_or_insert_with(|| Arc::new(PadLines::new(UART_LINES, &[true, true])))
            .clone()
    }

    /// Engine cycles in one bit period.
    ///
    /// Derived FROM [`Self::cycles_per_byte`] rather than recomputed from
    /// `CLKDIV`, so the rate the trace measures can never disagree with the rate
    /// the shift register actually drained at — the two would otherwise differ
    /// by integer rounding, and a waveform that is a cycle per bit off from the
    /// model that produced it is exactly the kind of wrong that looks right.
    ///
    /// `None` below two cycles per bit: [`crate::peripherals::wave_plan::WavePlan`]
    /// cannot keep a period's halves distinct there, so nothing honest can be
    /// drawn. Unreachable at any real baud rate — `CLKDIV` resets to 694
    /// (115200 baud at the 80 MHz APB source), which is 2082 CPU cycles per bit
    /// on the C3.
    fn wire_bit_time(&self) -> Option<u64> {
        let bit = self.cycles_per_byte() / FRAME_BITS;
        (bit >= 2).then_some(bit)
    }

    /// Queue a character that has just left the shift register. Buffered, not
    /// published — see [`Self::wire_flush`].
    fn wire_push(&mut self, byte: u8) {
        if self.lines.is_some() && self.wire_bit_time().is_some() {
            self.wire_chars.push(byte);
        }
    }

    /// Paint the characters this drain shifted out onto the routed TX pads.
    ///
    /// Unlike the STM32/PL011 `Uart`, this model does NOT need to hold a burst
    /// waiting for the wire: it already shifts at the programmed baud rate, and
    /// [`Self::drain_cycles`] only pops a character once a full frame time has
    /// elapsed for it. So by the moment this runs, every buffered character has
    /// genuinely had its wire time — which is why it narrates unconditionally
    /// instead of pacing against a deadline.
    ///
    /// What it still must respect is the capture layer: `LogicTap::push_at` →
    /// `LogicCapture::ingest_push` accepts stamps in the PAST only and keeps one
    /// level per channel per cycle. So the burst is drawn as one waveform ENDING
    /// at `now` and reaching no further back than the previous flush, exactly as
    /// the I²C and SPI narrators publish.
    fn wire_flush(&mut self) {
        if self.wire_chars.is_empty() {
            return;
        }
        let (Some(lines), Some(clock)) = (self.lines.clone(), self.clock.clone()) else {
            // No cycle axis (a hand-built bus, a caller ticking us directly):
            // there is nowhere to place a waveform, so drop rather than grow.
            self.wire_chars.clear();
            return;
        };
        let Some(bit_time) = self.wire_bit_time() else {
            self.wire_chars.clear();
            return;
        };
        let now = clock.now();
        let mut narrator = UartNarrator::with_lines(
            LINE_TX,
            &[lines.level(LINE_TX), lines.level(LINE_RX)],
            bit_time,
        );
        for &byte in &self.wire_chars {
            narrator.frame(byte, UartFraming::default());
        }
        if let NarrationFit::LevelsOnly { .. } =
            narrator.emit_between(&lines, self.wave_cursor, now)
        {
            // Fewer cycles exist than the waveform has transitions, so nothing
            // was drawn. KEEP the characters and the cursor: `now` only grows,
            // so a later drain will have the room. Clearing here would delete
            // bytes that really crossed the wire and advance the cursor past
            // cycles nothing painted — silent, unrecoverable loss, and the
            // reason `emit_between` is `#[must_use]`.
            if self.wire_chars.len() > WIRE_BURST_CAP {
                // …except when the caller advances no cycles at all, where
                // "later" never comes. Give up on the timeline rather than the
                // memory; the levels above were already applied.
                self.wire_chars.clear();
                self.wave_cursor = now;
            }
            return;
        }
        self.wave_cursor = now;
        self.wire_chars.clear();
    }

    /// Shared handle to the external RX queue. Bytes pushed into it are
    /// delivered to the RX FIFO; mirrors `Uart::rx_buffer`.
    pub fn rx_buffer(&self) -> Arc<Mutex<VecDeque<u8>>> {
        self.rx_source_exposed.set(true);
        Arc::clone(&self.rx_source)
    }

    /// Drop the cycle clock so `uses_scheduler()` goes false and this instance
    /// falls back to the legacy per-cycle walk. Used by the walk-vs-scheduler
    /// differentials to build the reference config from the same bus assembly
    /// (mirrors `Esp32c3Spi::force_legacy_walk`).
    pub fn force_legacy_walk(&mut self) {
        self.clock = None;
    }

    /// Move any externally-injected bytes into the RX FIFO, returning how many
    /// moved. Called before every register access (reads take `&self`, hence
    /// the `RefCell`) so injection lands regardless of tick cadence — under the
    /// event scheduler an idle UART may not tick at all.
    fn ingest_rx_source(&self) -> usize {
        if !self.rx_source_exposed.get() {
            return 0;
        }
        let Ok(mut src) = self.rx_source.lock() else {
            return 0;
        };
        let mut moved = 0;
        let mut rx = self.rx_fifo.borrow_mut();
        while rx.len() < FIFO_LEN {
            match src.pop_front() {
                Some(b) => {
                    rx.push_back(b);
                    self.trace.push(
                        &self.trace_name,
                        crate::bus::bus_trace::BusPayload::Uart {
                            direction: crate::bus::bus_trace::BusDir::Rx,
                            byte: b,
                        },
                    );
                    moved += 1;
                }
                None => break,
            }
        }
        // Latch RXFIFO_TOUT here (not only on &mut paths): int_raw / STATUS
        // reads take &self and used to drain without raising the edge, so a
        // later on_event saw an empty source and the RX timeout IRQ was lost.
        if moved > 0 {
            self.int_raw_sticky
                .set(self.int_raw_sticky.get() | INT_RXFIFO_TOUT);
        }
        moved
    }

    /// `ingest_rx_source` plus the `RXFIFO_TOUT` latch that [`Self::push_rx`]
    /// sets — the tick path can take `&mut self`, so it can raise the edge bit.
    fn ingest_rx_source_mut(&mut self) {
        // Latch lives inside ingest_rx_source (Cell) so &self / &mut agree.
        let _ = self.ingest_rx_source();
    }

    /// Whether the external RX queue (test-script `uart_injections` / interactive
    /// serial) still holds bytes that have not been moved into the FIFO.
    fn rx_source_has_pending(&self) -> bool {
        if !self.rx_source_exposed.get() {
            return false;
        }
        self.rx_source
            .lock()
            .map(|s| !s.is_empty())
            .unwrap_or(false)
    }

    /// Give each attached peer `cycles` of simulated time and deliver whatever
    /// it emits into the RX FIFO. The counterpart to the `on_tx_byte` forward
    /// in `drain_cycles`: together they make a cross-linked UART bidirectional.
    ///
    /// No-op with nothing attached, which is every ordinary instance.
    fn poll_attached_streams(&mut self, cycles: u64) {
        if self.attached_streams.is_empty() {
            return;
        }
        let hz = self.cpu_clock_hz.max(1);
        let elapsed_us = (cycles.saturating_mul(1_000_000) / hz).min(u32::MAX as u64) as u32;
        let mut bytes = Vec::new();
        for stream in &mut self.attached_streams {
            if let Some(byte) = stream.poll(elapsed_us) {
                bytes.push(byte);
            }
        }
        for byte in bytes {
            self.push_rx(byte);
        }
    }

    /// Set or clear the byte-capture sink (does not change `echo_stdout`).
    pub fn set_sink(&mut self, sink: Option<Arc<Mutex<Vec<u8>>>>) {
        self.sink = sink;
        self.merge = None;
    }

    /// Silence the host-console echo when the caller asks for capture-only
    /// output (the browser bridge, or the CLI's `--no-uart-stdout`).
    ///
    /// Echo can only be turned OFF here, never on: which instance is the
    /// console is decided at construction (UART0 yes, UART1/UART2 no), so a
    /// run-level "echo" flag must not promote a quiet instance into one.
    pub fn silence_stdout_echo_if(&mut self, echo_stdout: bool) {
        self.echo_stdout &= echo_stdout;
    }

    /// Inject a byte into the RX FIFO. Latches RXFIFO_OVF if the FIFO is full
    /// (the byte is dropped, as on silicon); otherwise latches RXFIFO_TOUT to
    /// signal waiting data.
    pub fn push_rx(&mut self, byte: u8) {
        let mut rx = self.rx_fifo.borrow_mut();
        if rx.len() < FIFO_LEN {
            rx.push_back(byte);
            // Only a byte that actually landed is traced. A byte dropped into a
            // full FIFO never existed as far as the firmware is concerned, and
            // tracing it would make the analyzer disagree with the model about
            // what arrived.
            self.trace.push(
                &self.trace_name,
                crate::bus::bus_trace::BusPayload::Uart {
                    direction: crate::bus::bus_trace::BusDir::Rx,
                    byte,
                },
            );
            self.int_raw_sticky
                .set(self.int_raw_sticky.get() | INT_RXFIFO_TOUT);
        } else {
            self.int_raw_sticky
                .set(self.int_raw_sticky.get() | INT_RXFIFO_OVF);
        }
    }

    #[inline]
    fn reg(&self, off: u64) -> u32 {
        self.regs.get(off)
    }

    /// Look up write mask for a config register offset. Returns None if not a
    /// config register (caller should ignore write).
    fn config_mask(off: u64) -> Option<u32> {
        CONFIG_REGS
            .iter()
            .find(|&&(o, _, _)| o == off)
            .map(|&(_, _, mask)| mask)
    }

    /// Return constant reset value for a read-only status register, or None if
    /// `off` is not in the read-only table.
    fn readonly_value(off: u64) -> Option<u32> {
        READONLY_REGS
            .iter()
            .find(|&&(o, _)| o == off)
            .map(|&(_, reset)| reset)
    }

    fn txfifo_empty_thrhd(&self) -> usize {
        ((self.reg(OFF_CONF1) >> 10) & 0x3FF) as usize
    }

    fn rxfifo_full_thrhd(&self) -> usize {
        (self.reg(OFF_CONF1) & 0x3FF) as usize
    }

    /// Sim ticks to shift one 10-bit frame: `10 * clkdiv` UART-clock cycles,
    /// scaled to CPU-clock ticks. Clamped to ≥1 so progress is always made.
    fn cycles_per_byte(&self) -> u64 {
        let clkdiv = (self.reg(OFF_CLKDIV) & 0xFFF) as u64;
        let clkdiv = if clkdiv == 0 {
            RESET_CLKDIV as u64
        } else {
            clkdiv
        };
        (10 * clkdiv * self.cpu_clock_hz / self.function_clock_hz().max(1)).max(1)
    }

    /// The UART function clock: `uart_sclk_hz`, or, once firmware has
    /// programmed `CLK_CONF` on a part with `sclk_sel_hz`, the selected
    /// source divided by `SCLK_DIV_NUM + 1` (the DIV_A/DIV_B fraction is
    /// ignored, as the CLKDIV fraction is).
    fn function_clock_hz(&self) -> u64 {
        let Some(table) = self.sclk_sel_hz.filter(|_| self.clk_conf_programmed) else {
            return self.uart_sclk_hz;
        };
        let conf = self.reg(OFF_CLK_CONF);
        match table[((conf >> 20) & 0x3) as usize] {
            0 => self.uart_sclk_hz,
            hz => hz / (u64::from((conf >> 12) & 0xFF) + 1),
        }
    }

    /// INT_RAW = latched edge bits OR the live level conditions.
    ///
    /// Ingests any pending external RX first: under the event-scheduler an idle
    /// UART may never tick, and `matrix_irq_sources_into` / status reads are the
    /// only places an IRQ-driven guest (Arduino HardwareSerial) learns that
    /// injected bytes have arrived.
    fn int_raw(&self) -> u32 {
        self.ingest_rx_source();
        let mut v = self.int_raw_sticky.get();
        if self.tx_fifo.len() < self.txfifo_empty_thrhd() {
            v |= INT_TXFIFO_EMPTY;
        }
        if self.rx_fifo.borrow().len() >= self.rxfifo_full_thrhd().max(1) {
            v |= INT_RXFIFO_FULL;
        }
        v
    }

    /// STATUS (0x1C): live RXFIFO_CNT[9:0] + TXFIFO_CNT[25:16] + static line-idle bits.
    fn status_word(&self) -> u32 {
        let dynamic = ((self.rx_fifo.borrow().len() as u32) & 0x3FF)
            | (((self.tx_fifo.len() as u32) & 0x3FF) << 16);
        dynamic | STATUS_IDLE_BITS
    }

    /// ESP32-C6: remap offset 0x70 to idle `UART_FSM_STATUS` (see field docs).
    pub fn with_c6_reg_map(mut self) -> Self {
        self.c6_reg_map = true;
        self
    }

    /// Override the UART source clock for SoCs whose APB clock differs from
    /// the shared model's 80 MHz default.
    pub fn with_uart_sclk_hz(mut self, uart_sclk_hz: u64) -> Self {
        self.uart_sclk_hz = uart_sclk_hz.max(1);
        self
    }

    /// Pace from `CLK_CONF.SCLK_SEL` once firmware programs it: `hz[sel]` is
    /// the source behind each selector value, 0 for a reserved one.
    pub fn with_sclk_sel_hz(mut self, hz: [u64; 4]) -> Self {
        self.sclk_sel_hz = Some(hz);
        self
    }

    /// Word value for a non-FIFO register read.
    fn read_reg_word(&self, word_off: u64) -> u32 {
        // C6: 0x70 is FSM_STATUS (ST_URX_OUT[3:0] | ST_UTX_OUT[7:4]), reset 0.
        // Mask-ROM uart_tx_wait_idle polls ST_UTX_OUT == 0; the C3 POSPULSE
        // reset value 0xFFF at this offset wedges that poll forever.
        if self.c6_reg_map && word_off == OFF_POSPULSE {
            return 0;
        }
        match word_off {
            OFF_INT_RAW => self.int_raw(),
            OFF_INT_ST => self.int_raw() & self.reg(OFF_INT_ENA),
            OFF_STATUS => self.status_word(),
            o => {
                // Check read-only status registers first (constant return).
                if let Some(val) = Self::readonly_value(o) {
                    return val;
                }
                // Config registers: return stored (masked) value.
                if Self::config_mask(o).is_some() {
                    return self.reg(o);
                }
                0
            }
        }
    }

    /// Pop one RX byte (the FIFO-read side effect).
    fn pop_rx(&self) -> u8 {
        self.rx_fifo.borrow_mut().pop_front().unwrap_or(0)
    }

    fn push_tx(&mut self, byte: u8) {
        if self.tx_fifo.len() < FIFO_LEN {
            let was_idle = self.tx_fifo.is_empty();
            self.tx_fifo.push_back(byte);
            self.tx_active = true;
            // Anchor the shift register the cycle the FIFO goes non-empty, so
            // the first byte leaves exactly `cycles_per_byte()` later no matter
            // which path (walk tick or scheduled event) does the draining.
            if was_idle {
                self.drain_anchor = self.clock.as_ref().map(|c| c.now());
            }
        }
    }

    /// Advance the shift register to absolute cycle `now`, emitting whatever
    /// bytes have finished their 10-bit frame in the elapsed window. Idempotent
    /// and monotonic: a `now` at or behind the anchor drains nothing.
    fn advance_to(&mut self, now: u64) {
        let anchor = match self.drain_anchor {
            Some(a) => a,
            None => {
                self.drain_anchor = Some(now);
                return;
            }
        };
        if now <= anchor {
            return;
        }
        self.drain_anchor = Some(now);
        self.drain_cycles(now - anchor);
    }

    /// Feed `cycles` of elapsed time to the shift register and emit each byte
    /// whose frame completes. The one place a TX byte reaches the sink.
    fn drain_cycles(&mut self, cycles: u64) {
        if self.tx_fifo.is_empty() {
            self.drain_accum = 0;
            // Still retry a narration the last drain could not place: `now` has
            // moved on, so cycles that did not exist then may exist now. An
            // empty buffer makes this one `is_empty` check.
            self.wire_flush();
            return;
        }
        self.drain_accum += cycles;
        let per_byte = self.cycles_per_byte();
        while self.drain_accum >= per_byte && !self.tx_fifo.is_empty() {
            self.drain_accum -= per_byte;
            if let Some(byte) = self.tx_fifo.pop_front() {
                // The wire sees the byte at the SAME choke point the sink does,
                // for the same reason: a byte leaves the shift register exactly
                // once, and this is that once.
                self.wire_push(byte);
                self.trace.push(
                    &self.trace_name,
                    crate::bus::bus_trace::BusPayload::Uart {
                        direction: crate::bus::bus_trace::BusDir::Tx,
                        byte,
                    },
                );
                if let Some(sink) = &self.sink {
                    if let Ok(mut g) = sink.lock() {
                        g.push(byte);
                    }
                } else if let Some((merge, ch)) = &self.merge {
                    merge.push(*ch, &[byte]);
                }
                // A byte leaves the shift register exactly once, so this is the
                // one place a peer can observe our TX — same point the sink
                // sees it, hence the same baud pacing.
                for stream in &mut self.attached_streams {
                    stream.on_tx_byte(byte);
                }
                if self.echo_stdout {
                    let _ = io::stdout().write_all(&[byte]);
                    let _ = io::stdout().flush();
                }
                // Loopback: TXD is tied to RXD inside the UART, so the byte
                // lands in our own RX FIFO the moment its frame completes.
                // The sink and pad still see it; the TRM does not say whether
                // the TXD pad also toggles in loopback mode.
                if self.loopback() {
                    self.push_rx(byte);
                }
            }
            if self.tx_fifo.is_empty() && self.tx_active {
                self.int_raw_sticky
                    .set(self.int_raw_sticky.get() | INT_TX_DONE); // last byte shifted out
                self.tx_active = false;
            }
        }
        // Paint whatever this window shifted out. Inert (one `is_empty`) on
        // every bus that has not routed a TX pad, which is every ESP lab that
        // existed before this.
        self.wire_flush();
    }

    /// CONF0.LOOPBACK, at the bit position of this instance's register map.
    fn loopback(&self) -> bool {
        let bit = if self.c6_reg_map {
            CONF0_LOOPBACK_C6
        } else {
            CONF0_LOOPBACK
        };
        self.reg(OFF_CONF0) & bit != 0
    }

    /// Apply a CONF0 write: the RXFIFO_RST/TXFIFO_RST pulse bits flush a FIFO.
    fn apply_conf0(&mut self, value: u32) {
        if value & CONF0_RXFIFO_RST != 0 {
            self.rx_fifo.borrow_mut().clear();
        }
        if value & CONF0_TXFIFO_RST != 0 {
            self.tx_fifo.clear();
            self.tx_active = false;
            self.drain_accum = 0;
        }
    }

    /// Write a config register word, applying mask and CONF0 side-effects.
    fn write_config_reg(&mut self, off: u64, value: u32) {
        if let Some(mask) = Self::config_mask(off) {
            let mut masked = value & mask;
            if off == OFF_ID && !self.c6_reg_map {
                // The register sync completes at once: REG_UPDATE reads 0.
                masked &= !ID_REG_UPDATE;
            }
            self.regs.set(off, masked);
            if off == OFF_CLK_CONF {
                self.clk_conf_programmed = true;
            }
            if off == OFF_CONF0 {
                self.apply_conf0(masked);
            }
        }
        // If not a config register: silently ignored (read-only or unmapped).
    }
}

impl crate::peripherals::uart::UartStreamHost for EspUart {
    fn attach_stream_device(&mut self, dev: Box<dyn crate::peripherals::uart::UartStreamDevice>) {
        self.attached_streams.push(dev);
    }

    fn detach_console_sink(&mut self) {
        self.sink = None;
        self.merge = None;
        self.echo_stdout = false;
    }

    fn hosts_protocol_peer(&self) -> bool {
        self.attached_streams
            .iter()
            .any(|s| s.carries_protocol_octets())
    }
}

impl Peripheral for EspUart {
    fn set_console_merge(&mut self, merge: Arc<crate::console::ConsoleMerge>, ch: usize) -> bool {
        self.sink = None;
        self.merge = Some((merge, ch));
        true
    }

    fn line_names(&self) -> &'static [&'static str] {
        UART_LINES
    }

    fn wire_lines(&self) -> Option<&PadLines> {
        self.lines.as_deref()
    }

    fn bus_trace_handle(&self) -> Option<crate::bus::bus_trace::BusTrace> {
        Some(self.trace.clone())
    }

    /// Join the machine's one bus trace. Before this existed, an ESP32-C3 or
    /// ESP32 UART recorded nothing anywhere: the browser found UARTs by
    /// `downcast_ref::<Uart>()`, which this model is not, so the logic
    /// analyzer's UART panel was permanently empty on every ESP lab — with no
    /// error to say so.
    fn attach_bus_trace(&mut self, name: &str, trace: &crate::bus::bus_trace::BusTrace) {
        self.trace = trace.clone();
        self.trace_name = name.to_string();
    }

    fn read(&self, offset: u64) -> SimResult<u8> {
        self.ingest_rx_source();
        if offset & !3 == OFF_FIFO {
            // Only the low byte carries RX data and consumes a FIFO entry.
            return Ok(if offset & 3 == 0 { self.pop_rx() } else { 0 });
        }
        let word = self.read_reg_word(offset & !3);
        Ok(((word >> ((offset & 3) * 8)) & 0xFF) as u8)
    }

    fn read_u32(&self, offset: u64) -> SimResult<u32> {
        self.ingest_rx_source();
        if offset & !3 == OFF_FIFO {
            return Ok(self.pop_rx() as u32);
        }
        Ok(self.read_reg_word(offset & !3))
    }

    fn repeat_stable_read_u32(&self, offset: u64, count: u32) -> Option<SimResult<u32>> {
        // STATUS is a pure snapshot. With no exposed RX producer its FIFO
        // counts can change only on a guest write or the UART's next scheduled
        // drain event; the CPU coalescer is already clamped before that event.
        // Count is consumed by SystemBus accounting rather than the device.
        let _ = count;
        if offset & !3 == OFF_STATUS && !self.rx_source_exposed.get() {
            Some(Ok(self.status_word()))
        } else {
            None
        }
    }

    fn write(&mut self, offset: u64, value: u8) -> SimResult<()> {
        let word_off = offset & !3;
        match word_off {
            OFF_FIFO if offset & 3 == 0 => self.push_tx(value),
            OFF_INT_CLR => self
                .int_raw_sticky
                .set(self.int_raw_sticky.get() & !((value as u32) << ((offset & 3) * 8))),
            // Read-only status registers: ignore writes.
            o if Self::readonly_value(o).is_some() => {}
            // STATUS: ignore writes.
            OFF_STATUS => {}
            o => {
                // Config register: read-modify-write the byte lane.
                if Self::config_mask(o).is_some() {
                    let mut w = self.reg(o);
                    let shift = (offset & 3) * 8;
                    w &= !(0xFFu32 << shift);
                    w |= (value as u32) << shift;
                    self.write_config_reg(o, w);
                }
                // Unmapped offsets: silently ignored.
            }
        }
        Ok(())
    }

    fn write_u32(&mut self, offset: u64, value: u32) -> SimResult<()> {
        match offset & !3 {
            OFF_FIFO => self.push_tx((value & 0xFF) as u8),
            OFF_INT_CLR => self.int_raw_sticky.set(self.int_raw_sticky.get() & !value), // W1C
            // Read-only status registers: ignore writes.
            o if Self::readonly_value(o).is_some() => {}
            // STATUS: ignore writes.
            OFF_STATUS => {}
            o => {
                self.write_config_reg(o, value);
            }
        }
        Ok(())
    }

    fn tick(&mut self) -> PeripheralTickResult {
        self.tick_elapsed(1)
    }

    /// Shift TX bytes out at the baud rate over `cycles` of elapsed time.
    ///
    /// The drain is measured in CYCLES, never in tick calls, so the baud rate
    /// is independent of `peripheral_tick_interval` — the bus hands the batched
    /// interval in here. Deliberately does NOT consult the cycle clock: the
    /// walk is the caller, and a caller that drives `tick()` directly (the GDMA
    /// UART-TX descriptor tests) advances no bus cycles, so a clock-derived
    /// delta would be zero and nothing would ever shift out. The scheduler path
    /// (`on_event`) is the one that anchors to absolute cycles.
    fn tick_elapsed(&mut self, cycles: u64) -> PeripheralTickResult {
        self.ingest_rx_source_mut();
        self.poll_attached_streams(cycles);
        self.drain_cycles(cycles);

        let asserting = self.int_raw() & self.reg(OFF_INT_ENA);
        PeripheralTickResult {
            explicit_irqs: if asserting != 0 {
                Some(vec![self.source_id])
            } else {
                None
            },
            ..PeripheralTickResult::default()
        }
    }

    fn uses_scheduler(&self) -> bool {
        cfg!(feature = "event-scheduler") && self.clock.is_some()
    }

    fn needs_legacy_walk(&self) -> bool {
        // Feature-off: walk drives TX/RX. Feature-on: scheduler path owns
        // TX drain AND cross-link stream poll (`on_event` / take_scheduled).
        !self.uses_scheduler()
    }

    fn attach_cycle_clock(&mut self, clock: CycleClock) {
        self.clock = Some(clock);
    }

    fn matrix_irq_sources_into(&self, out: &mut Vec<u32>) {
        if self.int_raw() & self.reg(OFF_INT_ENA) != 0 {
            out.push(self.source_id);
        }
    }

    /// The fixed interrupt-matrix source this instance was built with — 43/44
    /// on the C6, 21/22 on the C3, 27/28/29 on the S3. Exposes the constructor
    /// argument through the capability surface so the descriptor -> model
    /// wiring (`irq:` -> source id) can be asserted without a downcast, the
    /// same way the C3/C6 I²C engine does.
    fn matrix_irq_source_id(&self) -> Option<u32> {
        Some(self.source_id)
    }

    fn take_scheduled_events(&mut self) -> Vec<(u64, u32)> {
        if !self.uses_scheduler() {
            return Vec::new();
        }
        // Pace TX while the FIFO has data; also keep a cadence when a
        // cross-link stream is attached so peer RX is polled under walk-
        // free (world_esp32c3_pingpong). Level IRQs ride matrix export.
        // The wake lands on the cycle the in-flight byte's frame completes,
        // measured from the anchor set when the FIFO went non-empty — not
        // `per_byte` from whenever the bus happened to poll us. That is what
        // keeps the scheduler byte-identical to the per-cycle walk.
        let need_tx = !self.tx_fifo.is_empty();
        let need_stream = !self.attached_streams.is_empty();
        // External RX injections push into `rx_source` with no guest MMIO write,
        // so the write-side harvest never re-arms us. Wake ASAP when the queue
        // has pending bytes so `on_event` can ingest + raise RXFIFO_TOUT.
        let need_rx = self.rx_source_has_pending();
        if !(need_tx || need_stream || need_rx) || self.scheduled {
            return Vec::new();
        }
        self.scheduled = true;
        let per_byte = self.cycles_per_byte().max(1);
        if need_tx {
            let elapsed = self
                .drain_anchor
                .and_then(|a| self.clock.as_ref().map(|c| c.now().saturating_sub(a)))
                .unwrap_or(0);
            let done = self.drain_accum + elapsed;
            return vec![(per_byte.saturating_sub(done).max(1), UART_WAKE_TOKEN)];
        }
        if need_rx && !need_stream {
            // One-cycle wake: move injected bytes into the FIFO and raise IRQ.
            return vec![(1, UART_WAKE_TOKEN)];
        }
        // Stream-only (or stream+rx): poll peer at baud-paced intervals.
        vec![(per_byte, UART_WAKE_TOKEN)]
    }

    fn on_event(
        &mut self,
        _event_token: u32,
        _sched: &mut crate::sched::EventScheduler,
        _bus: &mut dyn crate::Bus,
    ) -> crate::sched::EventResult {
        // Drain by REAL elapsed cycles, anchored at the push that filled the
        // FIFO — not "one byte per event". That is what puts each byte on the
        // same absolute cycle the per-cycle walk would, keeping the two paths
        // byte-identical instead of drifting by the event phase.
        let per_byte = self.cycles_per_byte().max(1);
        self.ingest_rx_source_mut();
        // Cross-link peers are polled from the walk's `tick_elapsed`; under
        // scheduler mode the walk is deleted, so poll here with the same
        // baud-paced quantum or RX starves (server: no PONG).
        if !self.attached_streams.is_empty() {
            self.poll_attached_streams(per_byte);
        }
        if let Some(now) = self.clock.as_ref().map(|c| c.now()) {
            self.advance_to(now);
        } else {
            self.drain_cycles(per_byte);
        }
        let keep = !self.tx_fifo.is_empty()
            || !self.attached_streams.is_empty()
            || self.rx_source_has_pending();
        self.scheduled = keep;
        let mut explicit_irqs = Vec::new();
        if self.int_raw() & self.reg(OFF_INT_ENA) != 0 {
            explicit_irqs.push(self.source_id);
        }
        // Re-arm on the NEXT frame boundary: `drain_accum` carries whatever
        // sub-frame remainder survived this drain, so the byte cadence stays
        // locked to the anchor instead of drifting a cycle per event.
        crate::sched::EventResult {
            explicit_irqs,
            reschedule_delay: keep.then_some(per_byte.saturating_sub(self.drain_accum).max(1)),
            ..Default::default()
        }
    }

    fn as_any(&self) -> Option<&dyn std::any::Any> {
        Some(self)
    }

    /// Byte-stream peers (sensor, GPS, modem) carry stimulus channels here as on
    /// every other UART model; without this a serial sensor on an ESP chip runs
    /// but can never be given a value.
    fn for_each_attached_sim_input(
        &mut self,
        f: &mut dyn FnMut(&mut dyn crate::sim_input::SimInput) -> bool,
    ) -> bool {
        self.attached_streams
            .iter_mut()
            .any(|s| s.as_sim_input_mut().is_some_and(&mut *f))
    }

    fn as_uart_stream_host(&mut self) -> Option<&mut dyn crate::peripherals::uart::UartStreamHost> {
        Some(self)
    }

    fn as_any_mut(&mut self) -> Option<&mut dyn std::any::Any> {
        Some(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The register file is a flat array, not a map: an offset outside its
    /// window is not stored at all. Every config register must therefore have
    /// a slot, or its writes would be dropped and its reads would answer 0
    /// forever — silently. Fails the moment someone adds a register past
    /// `OFF_ID` without widening `REG_WORDS`.
    #[test]
    fn every_config_reg_offset_has_a_slot() {
        for &(off, reset, mask) in CONFIG_REGS {
            let slot = RegFile::slot(off)
                .unwrap_or_else(|| panic!("config reg 0x{off:02X} has no slot in the register file (REG_WORDS={REG_WORDS})"));
            assert!(slot < REG_WORDS);
            // And the reset value survives a round trip through the file.
            let mut f = RegFile::default();
            f.set(off, reset & mask);
            assert_eq!(f.get(off), reset & mask, "round trip at 0x{off:02X}");
        }
        // Read-only status regs are answered from a constant table, never the
        // file, but they share the offset window — check it holds for them too.
        for &(off, _) in READONLY_REGS {
            assert!(
                RegFile::slot(off).is_some(),
                "read-only reg 0x{off:02X} is outside the register-file window"
            );
        }
    }

    /// The map this replaced returned `unwrap_or(0)` for any offset it had
    /// never seen. Preserve that exactly for never-written, unaligned and
    /// out-of-window offsets.
    #[test]
    fn unwritten_unaligned_and_out_of_window_offsets_read_zero() {
        let f = RegFile::default();
        assert_eq!(f.get(OFF_CONF1), 0, "never-written slot reads 0");
        assert_eq!(f.get(0x22), 0, "unaligned offset reads 0");
        assert_eq!(f.get(OFF_ID + 4), 0, "past the window reads 0");
        assert_eq!(f.get(0xFFFF_FFFF_FFFF_FFFC), 0, "far out of range reads 0");

        // Writes to those offsets are swallowed, not panics, and do not
        // corrupt a neighbouring slot.
        let mut f = RegFile::default();
        f.set(0x22, 0xDEAD_BEEF);
        f.set(OFF_ID + 4, 0xDEAD_BEEF);
        assert_eq!(f.get(0x20), 0);
        assert_eq!(f.get(0x24), 0);
        assert_eq!(f.get(OFF_ID), 0);
    }

    fn drain_all(u: &mut EspUart) {
        for _ in 0..(u.cycles_per_byte() * (FIFO_LEN as u64 + 2)) {
            if u.tx_fifo.is_empty() {
                break;
            }
            u.tick();
        }
    }

    #[test]
    fn tx_fifo_fills_then_drains_to_sink() {
        let sink = Arc::new(Mutex::new(Vec::new()));
        let mut u = EspUart::new(false, 27);
        u.set_sink(Some(sink.clone()));
        for &b in b"Hi!" {
            u.push_tx(b);
        }
        assert_eq!(
            (u.status_word() >> 16) & 0x3FF,
            3,
            "TXFIFO_CNT reflects fill"
        );
        assert!(sink.lock().unwrap().is_empty(), "nothing shifted out yet");
        drain_all(&mut u);
        assert_eq!(sink.lock().unwrap().as_slice(), b"Hi!");
        assert_eq!((u.status_word() >> 16) & 0x3FF, 0, "FIFO drained");
    }

    #[test]
    fn fifo_full_drops_excess() {
        let mut u = EspUart::new(false, 27);
        for i in 0..(FIFO_LEN + 10) {
            u.push_tx(i as u8);
        }
        assert_eq!(u.tx_fifo.len(), FIFO_LEN);
    }

    #[test]
    fn rx_read_pops_and_consumes() {
        let mut u = EspUart::new(false, 28);
        u.push_rx(b'A');
        u.push_rx(b'B');
        assert_eq!(u.status_word() & 0x3FF, 2, "RXFIFO_CNT=2");
        assert_eq!(
            u.read_u32(OFF_FIFO).unwrap(),
            b'A' as u32,
            "first read pops A"
        );
        assert_eq!(u.status_word() & 0x3FF, 1, "one consumed");
        assert_eq!(u.read(OFF_FIFO).unwrap(), b'B', "byte read pops B");
        assert_eq!(u.status_word() & 0x3FF, 0, "RX FIFO empty");
        assert_eq!(u.read_u32(OFF_FIFO).unwrap(), 0, "empty read → 0");
    }

    #[test]
    fn txfifo_empty_is_level_below_threshold() {
        let mut u = EspUart::new(false, 27);
        assert_eq!(u.int_raw() & INT_TXFIFO_EMPTY, INT_TXFIFO_EMPTY);
        u.write_u32(OFF_INT_ENA, INT_TXFIFO_EMPTY).unwrap();
        assert_eq!(u.tick().explicit_irqs, Some(vec![27]));
        for i in 0..100u8 {
            u.push_tx(i);
        }
        assert_eq!(u.int_raw() & INT_TXFIFO_EMPTY, 0, "above threshold");
    }

    #[test]
    fn tx_done_latches_and_clears_via_int_clr_w1c() {
        let mut u = EspUart::new(false, 27);
        u.push_tx(b'Z');
        assert!(!u.tx_active || u.int_raw() & INT_TX_DONE == 0);
        drain_all(&mut u);
        assert_eq!(u.int_raw() & INT_TX_DONE, INT_TX_DONE);
        u.write_u32(OFF_INT_CLR, INT_TX_DONE).unwrap();
        assert_eq!(u.int_raw() & INT_TX_DONE, 0);
    }

    #[test]
    fn rx_overflow_latches_ovf() {
        let mut u = EspUart::new(false, 27);
        for i in 0..(FIFO_LEN + 5) {
            u.push_rx(i as u8);
        }
        assert_eq!(u.rx_fifo.borrow().len(), FIFO_LEN, "RX capped");
        assert_eq!(
            u.int_raw() & INT_RXFIFO_OVF,
            INT_RXFIFO_OVF,
            "overflow latched"
        );
        u.write_u32(OFF_INT_CLR, INT_RXFIFO_OVF).unwrap();
        assert_eq!(u.int_raw() & INT_RXFIFO_OVF, 0);
    }

    #[test]
    fn conf0_reset_bits_flush_fifos() {
        let mut u = EspUart::new(false, 27);
        u.push_tx(b'x');
        u.push_rx(b'y');
        // TXFIFO_RST (b18) + RXFIFO_RST (b17) pulse → both FIFOs cleared.
        u.write_u32(OFF_CONF0, CONF0_TXFIFO_RST | CONF0_RXFIFO_RST)
            .unwrap();
        assert_eq!(u.tx_fifo.len(), 0, "TX FIFO flushed");
        assert_eq!(u.rx_fifo.borrow().len(), 0, "RX FIFO flushed");
    }

    #[test]
    fn loopback_feeds_shifted_out_tx_bytes_into_the_rx_fifo() {
        let sink = Arc::new(Mutex::new(Vec::new()));
        let mut u = EspUart::new(false, 28);
        u.set_sink(Some(sink.clone()));
        u.write_u32(OFF_CONF0, RESET_CONF0 | CONF0_LOOPBACK)
            .unwrap();
        for &b in b"ok" {
            u.push_tx(b);
        }
        assert_eq!(
            u.rx_fifo.borrow().len(),
            0,
            "nothing arrives before the frame ends"
        );
        drain_all(&mut u);
        assert_eq!(u.read_u32(OFF_FIFO).unwrap(), b'o' as u32);
        assert_eq!(u.read_u32(OFF_FIFO).unwrap(), b'k' as u32);
        assert_ne!(u.int_raw() & INT_RXFIFO_TOUT, 0, "RX data latches TOUT");
        assert_eq!(sink.lock().unwrap().as_slice(), b"ok", "sink still sees TX");

        // Loopback off (reset CONF0): TX no longer reaches RX.
        u.write_u32(OFF_CONF0, RESET_CONF0).unwrap();
        u.push_tx(b'z');
        drain_all(&mut u);
        assert_eq!(u.rx_fifo.borrow().len(), 0);
    }

    #[test]
    fn c6_map_loopback_is_conf0_bit_12() {
        let mut u = EspUart::new(false, 43).with_c6_reg_map();
        u.write_u32(OFF_CONF0, CONF0_LOOPBACK).unwrap();
        u.push_tx(b'a');
        drain_all(&mut u);
        assert_eq!(u.rx_fifo.borrow().len(), 0, "bit 14 is not LOOPBACK on C6");
        u.write_u32(OFF_CONF0, CONF0_LOOPBACK_C6).unwrap();
        u.push_tx(b'b');
        drain_all(&mut u);
        assert_eq!(u.read_u32(OFF_FIFO).unwrap(), b'b' as u32);
    }

    /// esp-hal `Uart::new` writes ID with REG_UPDATE set and spins until it
    /// reads 0; a stored bit hung UART1 bring-up on the ESP32-C2.
    #[test]
    fn id_reg_update_self_clears_and_keeps_the_other_bits() {
        let mut u = EspUart::new(false, 28);
        u.write_u32(OFF_ID, ID_REG_UPDATE | 0x0000_0500).unwrap();
        assert_eq!(u.read_u32(OFF_ID).unwrap(), 0x0000_0500);
        u.write_u32(OFF_ID, 0x4000_0500).unwrap();
        assert_eq!(
            u.read_u32(OFF_ID).unwrap(),
            0x4000_0500,
            "HIGH_SPEED stores"
        );
    }

    #[test]
    fn baud_timing_scales_with_clkdiv() {
        let u = EspUart::new(false, 27);
        // RESET_CLKDIV=0x2B6=694; 10*694*240/80=20820 ticks/byte.
        assert_eq!(u.cycles_per_byte(), 20820); // 115200: 10*694*240/80
    }

    #[test]
    fn clk_conf_sclk_sel_paces_once_firmware_programs_it() {
        // C3: 160 MHz core; SCLK_SEL 1 = APB 80 MHz, 3 = XTAL 40 MHz.
        let mut u = EspUart::new_with_cpu_clock(false, 22, 160_000_000)
            .with_sclk_sel_hz([0, 80_000_000, 17_500_000, 40_000_000]);
        u.write_u32(OFF_CLKDIV, 347).unwrap(); // 40 MHz / 115200
                                               // Reset CLK_CONF selects XTAL, but nothing has programmed it yet:
                                               // the fixed 80 MHz source still paces.
        assert_eq!(u.cycles_per_byte(), 10 * 347 * 2);
        // esp-hal 1.2: SCLK_SEL = XTAL, DIV_NUM = 0.
        u.write_u32(OFF_CLK_CONF, (3 << 20) | (1 << 22)).unwrap();
        assert_eq!(u.cycles_per_byte(), 10 * 347 * 4);
        // APB with DIV_NUM = 1 is 40 MHz too.
        u.write_u32(OFF_CLK_CONF, (1 << 20) | (1 << 12)).unwrap();
        assert_eq!(u.cycles_per_byte(), 10 * 347 * 4);
        // A reserved selector falls back to the fixed source.
        u.write_u32(OFF_CLK_CONF, 0).unwrap();
        assert_eq!(u.cycles_per_byte(), 10 * 347 * 2);
    }

    #[test]
    fn config_registers_round_trip() {
        let mut u = EspUart::new(false, 27);
        u.write_u32(OFF_CLKDIV, 0x0030_015b).unwrap();
        u.write_u32(OFF_CONF1, 0x0080_0078).unwrap();
        // Mask is applied: CLKDIV mask=0x00F00FFF, CONF1 mask=0x00FFFFFF.
        assert_eq!(u.read_u32(OFF_CLKDIV).unwrap(), 0x0030_015b & MASK_CLKDIV);
        assert_eq!(u.read_u32(OFF_CONF1).unwrap(), 0x0080_0078 & MASK_CONF1);
    }

    // ---- New tests for faithful register coverage ----

    #[test]
    fn uart_config_registers_reset_values() {
        let u = EspUart::new(false, 27);
        assert_eq!(u.read_u32(OFF_CONF0).unwrap(), 0x1000_001C, "CONF0 reset");
        assert_eq!(u.read_u32(OFF_CONF1).unwrap(), 0x0001_8060, "CONF1 reset");
        assert_eq!(u.read_u32(OFF_CLKDIV).unwrap(), 0x0000_02B6, "CLKDIV reset");
        assert_eq!(
            u.read_u32(OFF_SWFC_CONF0).unwrap(),
            0x0000_4CE0,
            "SWFC_CONF0 reset"
        );
        assert_eq!(
            u.read_u32(OFF_AT_CMD_CHAR).unwrap(),
            0x0000_032B,
            "AT_CMD_CHAR reset"
        );
        assert_eq!(
            u.read_u32(OFF_MEM_CONF).unwrap(),
            0x0014_0012,
            "MEM_CONF reset"
        );
        assert_eq!(
            u.read_u32(OFF_CLK_CONF).unwrap(),
            0x0370_1000,
            "CLK_CONF reset"
        );
        assert_eq!(u.read_u32(OFF_DATE).unwrap(), 0x0200_8270, "DATE reset");
        assert_eq!(
            u.read_u32(OFF_ID).unwrap(),
            0x4000_0500,
            "ID reset (HW-validated)"
        );
        assert_eq!(
            u.read_u32(OFF_IDLE_CONF).unwrap(),
            0x0004_0100,
            "IDLE_CONF reset"
        );
    }

    #[test]
    fn uart_config_register_write_mask() {
        let mut u = EspUart::new(false, 27);
        // RX_FILT: mask=0x1FF
        u.write_u32(OFF_RX_FILT, 0xFFFF_FFFF).unwrap();
        assert_eq!(
            u.read_u32(OFF_RX_FILT).unwrap(),
            0x0000_01FF,
            "RX_FILT masked to 9 bits"
        );
        // FLOW_CONF: mask=0x3F
        u.write_u32(OFF_FLOW_CONF, 0xFFFF_FFFF).unwrap();
        assert_eq!(
            u.read_u32(OFF_FLOW_CONF).unwrap(),
            0x0000_003F,
            "FLOW_CONF masked to 6 bits"
        );
        // RS485_CONF: mask=0x3FF
        u.write_u32(OFF_RS485_CONF, 0xFFFF_FFFF).unwrap();
        assert_eq!(
            u.read_u32(OFF_RS485_CONF).unwrap(),
            0x0000_03FF,
            "RS485_CONF masked to 10 bits"
        );
    }

    #[test]
    fn uart_readonly_status_registers() {
        let mut u = EspUart::new(false, 27);
        // Read constants match SVD reset values.
        assert_eq!(
            u.read_u32(OFF_LOWPULSE).unwrap(),
            0x0000_0FFF,
            "LOWPULSE constant"
        );
        assert_eq!(
            u.read_u32(OFF_HIGHPULSE).unwrap(),
            0x0000_0FFF,
            "HIGHPULSE constant"
        );
        assert_eq!(
            u.read_u32(OFF_POSPULSE).unwrap(),
            0x0000_0FFF,
            "POSPULSE constant"
        );
        assert_eq!(
            u.read_u32(OFF_NEGPULSE).unwrap(),
            0x0000_0FFF,
            "NEGPULSE constant"
        );
        assert_eq!(
            u.read_u32(OFF_MEM_RX_STATUS).unwrap(),
            0x0010_0200,
            "MEM_RX_STATUS constant"
        );
        // Writes are ignored; read returns unchanged constant.
        u.write_u32(OFF_LOWPULSE, 0xDEAD_BEEF).unwrap();
        assert_eq!(
            u.read_u32(OFF_LOWPULSE).unwrap(),
            0x0000_0FFF,
            "LOWPULSE unchanged after write"
        );
        u.write_u32(OFF_MEM_RX_STATUS, 0xDEAD_BEEF).unwrap();
        assert_eq!(
            u.read_u32(OFF_MEM_RX_STATUS).unwrap(),
            0x0010_0200,
            "MEM_RX_STATUS unchanged after write"
        );
    }

    #[test]
    fn uart_status_has_idle_line_bits() {
        let u = EspUart::new(false, 27);
        let status = u.read_u32(OFF_STATUS).unwrap();
        assert_eq!(
            status & STATUS_IDLE_BITS,
            STATUS_IDLE_BITS,
            "STATUS must have 0xE000C000 idle-line bits set: got {:#010x}",
            status
        );
    }

    #[test]
    fn status_repeat_is_stable_only_without_an_external_rx_producer() {
        let u = EspUart::new(false, 27);
        let status = u.read_u32(OFF_STATUS).unwrap();
        assert_eq!(
            u.repeat_stable_read_u32(OFF_STATUS, 512)
                .expect("unexposed STATUS is stable")
                .unwrap(),
            status
        );
        assert!(
            u.repeat_stable_read_u32(OFF_FIFO, 512).is_none(),
            "FIFO reads consume data"
        );

        let source = u.rx_buffer();
        source.lock().unwrap().push_back(b'Z');
        assert!(
            u.repeat_stable_read_u32(OFF_STATUS, 512).is_none(),
            "an exposed producer can inject between reads"
        );
        assert_eq!(u.read_u32(OFF_FIFO).unwrap(), u32::from(b'Z'));
    }

    #[test]
    fn uart_status_dynamic_fifo_counts_preserved() {
        let mut u = EspUart::new(false, 27);
        u.push_rx(b'A');
        u.push_rx(b'B');
        u.push_tx(b'X');
        let status = u.read_u32(OFF_STATUS).unwrap();
        // RXFIFO_CNT[9:0]=2, TXFIFO_CNT[25:16]=1
        assert_eq!(status & 0x3FF, 2, "RXFIFO_CNT=2");
        assert_eq!((status >> 16) & 0x3FF, 1, "TXFIFO_CNT=1");
        // Static idle bits still present.
        assert_eq!(status & STATUS_IDLE_BITS, STATUS_IDLE_BITS);
    }

    /// Regression: `int_raw` must ingest external RX so STATUS/FIFO see the
    /// bytes without a prior tick, and must latch RXFIFO_TOUT on that &self
    /// path (default RXFIFO_FULL_THRHD is 96, so a short inject is TOUT-only).
    #[test]
    fn external_rx_inject_visible_in_status_without_tick() {
        let u = EspUart::new(false, 27);
        u.rx_buffer().lock().unwrap().extend(*b"state\n");
        assert_eq!(
            u.int_raw() & INT_RXFIFO_TOUT,
            INT_RXFIFO_TOUT,
            "&self ingest must latch RXFIFO_TOUT"
        );
        let status = u.read_u32(OFF_STATUS).unwrap();
        assert_eq!(status & 0x3FF, 6, "six injected bytes must land in RX FIFO");
        assert_eq!(u.read_u32(OFF_FIFO).unwrap(), u32::from(b's'));
    }

    /// Regression: mut ingest (tick / on_event) latches RXFIFO_TOUT so an
    /// IRQ-enabled guest is woken for a short inject below FULL threshold.
    #[test]
    fn tick_elapsed_latches_tout_for_pending_rx_source() {
        let mut u = EspUart::new(false, 27);
        u.write_u32(OFF_INT_ENA, INT_RXFIFO_TOUT).unwrap();
        u.rx_buffer().lock().unwrap().extend(*b"hi\n");
        let result = u.tick_elapsed(1);
        assert_eq!(
            u.int_raw() & INT_RXFIFO_TOUT,
            INT_RXFIFO_TOUT,
            "mut ingest must latch RXFIFO_TOUT"
        );
        // Prefer as_deref(): clippy option_as_ref_deref under -D warnings.
        assert_eq!(
            result.explicit_irqs.as_deref(),
            Some([27u32].as_slice()),
            "enabled TOUT must export the matrix source"
        );
        assert_eq!(u.read_u32(OFF_FIFO).unwrap(), u32::from(b'h'));
    }

    /// Regression: under the event-scheduler, a pending `rx_source` must arm
    /// `take_scheduled_events` so a mid-run injection is harvested without a
    /// guest UART MMIO write. No `#[cfg]` here — the event-scheduler cfg
    /// ratchet is full; skip at runtime when the feature is off.
    #[test]
    fn pending_rx_source_arms_scheduled_wake() {
        use crate::cycle_clock::CycleClock;
        use crate::Peripheral;
        let mut u = EspUart::new(false, 27);
        u.attach_cycle_clock(CycleClock::default());
        if !u.uses_scheduler() {
            return;
        }
        assert!(
            u.take_scheduled_events().is_empty(),
            "idle UART schedules nothing"
        );
        u.rx_buffer().lock().unwrap().extend(*b"hi\n");
        let ev = u.take_scheduled_events();
        assert_eq!(ev.len(), 1, "pending rx_source must arm a wake");
        assert_eq!(ev[0].1, UART_WAKE_TOKEN);
        assert!(
            u.take_scheduled_events().is_empty(),
            "second harvest is a no-op while scheduled"
        );
    }
}
