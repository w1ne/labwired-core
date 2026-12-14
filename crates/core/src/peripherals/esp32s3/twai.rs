// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

//! TWAI (Two-Wire Automotive Interface, CAN 2.0) controller — the one
//! Espressif SJA1000 PeliCAN model, shared by every ESP32 family.
//!
//! The TWAI peripheral is an SJA1000-style CAN controller in PeliCAN mode.
//! Its registers are physically 8-bit but are mapped at 32-bit spacing —
//! each logical register occupies the least-significant byte of a 32-bit
//! word at offsets +0x00, +0x04, +0x08, … This module mirrors the struct
//! field order in
//! `framework-espidf/components/soc/esp32s3/register/soc/twai_struct.h`;
//! the classic ESP32 (`soc/esp32/.../twai_struct.h`, TRM v4.6 §27) and the
//! C3/C6/S2 share the same word map. Two register differences are carried by
//! [`TwaiVariant`]:
//!
//! - BUS_TIMING_0.BAUD_PRESC is bits[5:0] on the classic ESP32 and
//!   bits[13:0] on the S2/S3/C3/C6;
//! - on the classic ESP32 (rev 2+) INTERRUPT_ENABLE bit 4 is BRP_DIV, which
//!   doubles the prescaler (ESP-IDF v4.4 `twai_ll_set_bus_timing` sets it for
//!   a BRP above 128). It is not an interrupt enable.
//!
//! Base addresses: classic `0x3FF6_B000` (source 45), S3 `0x6002_B000`
//! (source 37), C3 `0x6002_B000` (source 25), C6 `0x6000_B000` (source 46).
//!
//! ## Register map (offsets, derived from `twai_dev_t` field order)
//!
//! | Offset | Name              | Access | Notes |
//! |-------:|-------------------|--------|-------|
//! | 0x00   | MODE              | R/W    | bit0 reset_mode, bit1 listen_only, bit2 self_test, bit3 acceptance_filter (1 = single) |
//! | 0x04   | CMD               | W      | bit0 tx_req, bit1 abort_tx, bit2 release_rx_buf, bit3 clear_data_overrun, bit4 self_rx_req |
//! | 0x08   | STATUS            | RO     | bit0 rx_buf_st, bit1 data_overrun, bit2 tx_buf_st, bit3 tx_complete, bit4 rx_st, bit5 tx_st, bit6 err_st, bit7 bus_off, bit8 miss_st |
//! | 0x0C   | INTERRUPT         | RO/RC  | bit0 rx_int follows RX FIFO occupancy; bit1 tx_int, bit2 err_int, bit3 data_overrun_int, bit5 err_passive, bit6 arb_lost, bit7 bus_err are read-and-clear |
//! | 0x10   | INTERRUPT_ENABLE  | R/W    | same bit positions as INTERRUPT; gates IRQ emission (classic bit 4 = BRP_DIV) |
//! | 0x14   | (reserved)        | —      | |
//! | 0x18   | BUS_TIMING_0      | R/W*   | brp (bits[5:0] classic, bits[13:0] S3/C3), bits[15:14] sjw |
//! | 0x1C   | BUS_TIMING_1      | R/W*   | bits[3:0] tseg1, bits[6:4] tseg2, bit7 sam |
//! | 0x20   | (reserved)        | —      | output control, not supported |
//! | 0x24   | (reserved)        | —      | test register, not supported |
//! | 0x28   | (reserved)        | —      | |
//! | 0x2C   | ARB_LOST_CAP      | RO     | bits[4:0] alc (reads 0) |
//! | 0x30   | ERR_CODE_CAP      | RO     | error code capture (reads 0) |
//! | 0x34   | ERR_WARN_LIMIT    | R/W*   | bits[7:0] ewl |
//! | 0x38   | RX_ERR_CNT        | R/W*   | bits[7:0] rx error counter |
//! | 0x3C   | TX_ERR_CNT        | R/W*   | bits[7:0] tx error counter |
//! | 0x40..0x70 | TX/RX buffer  | R/W    | reset mode: ACR0..3 (0x40..0x4C), AMR0..3 (0x50..0x5C); operating mode: write = TX buffer, read = RX FIFO head |
//! | 0x74   | RX_MSG_CNT        | RO     | bits[6:0] rmc = frames in the RX FIFO |
//! | 0x78   | (reserved)        | —      | |
//! | 0x7C   | CLOCK_DIVIDER     | R/W    | bits[7:0] cd, bit8 clkout enable |
//!
//! `*` writable only in reset mode (SJA1000 PeliCAN; TRM v4.6 §27.3).
//!
//! ## reset_mode (MODE bit 0)
//!
//! The SJA1000 / TWAI powers up in *reset mode* (a.k.a. configuration mode):
//! `MODE.reset_mode = 1` at reset. Firmware configures BUS_TIMING, the
//! acceptance filter, and error counters while in reset mode, then clears
//! `MODE.reset_mode` to enter *operating mode*. The bit round-trips. On a
//! timed bus the controller sets it again itself on bus-off.
//!
//! ## INTERRUPT (0x0C): RX level and read-and-clear latches
//!
//! Per SJA1000 PeliCAN §6.4.6, RX interrupt stays asserted while the RX FIFO
//! is non-empty, including after an INTERRUPT read. Releasing the last frame
//! clears it. Reading INTERRUPT clears all other latched interrupt bits.
//! Because [`Peripheral::read`] takes `&self`, those latches are stored in a
//! [`Cell<u32>`]. Only the byte read containing the interrupt bits (the LSB)
//! performs the clear; high-byte reads have no side effects.
//!
//! ## Frames: the PeliCAN 13-byte buffer
//!
//! Byte 0 is the frame information (bit7 FF = extended, bit6 RTR,
//! bits[3:0] DLC). A standard frame has ID.28..21 in byte 1, ID.20..18 in
//! byte 2 bits[7:5] and data from byte 3; an extended frame has ID.28..21,
//! ID.20..13, ID.12..5 in bytes 1..3, ID.4..0 in byte 4 bits[7:3] and data
//! from byte 5. The RX FIFO holds 64 bytes, as on the SJA1000: a frame takes
//! 3 (standard) or 5 (extended) bytes plus its data bytes; a frame that does
//! not fit is lost with STATUS.data_overrun and the overrun interrupt.
//!
//! ## Untimed model (no CAN bus attached)
//!
//! Without a bus a transmit cannot be arbitrated, lost, or acknowledged by a
//! peer. `CMD.tx_req` is an instantaneous, always-successful transmission:
//! STATUS.tx_complete and STATUS.tx_buf_st are (re)asserted and `tx_int` is
//! latched. `CMD.self_rx_req` also loops the TX buffer back into the RX FIFO
//! (rx_buf_st, rx_int). This is the behaviour single-chip firmware (Arduino
//! L8 self-reception) relies on.
//!
//! ## Timed CAN bus mode
//!
//! On a world's timed bus ([`crate::network::timed_can`], `attach_timed`) a
//! transmission takes wire time and can fail:
//!
//! - `tx_req` / `self_rx_req` in operating mode with the TX buffer released
//!   queue the TX buffer, clear tx_buf_st and tx_complete and stamp the
//!   request cycle. `tx_req | abort_tx` in one write is the SJA1000
//!   single-shot transmission (no retransmission). `abort_tx` alone cancels
//!   a queued frame and releases the buffer.
//! - Success: tx_buf_st | tx_complete, `tx_int`; with self-reception the
//!   frame also enters the local RX FIFO. In self-test mode a missing ACK
//!   counts as success (SJA1000 self-test needs no ACK).
//! - Lost arbitration latches `arb_lost`; an error or a missing ACK latches
//!   `bus_err`. The frame is retried automatically, unless single-shot, which
//!   releases the buffer with tx_complete clear and `tx_int`.
//! - RX_ERR_CNT / TX_ERR_CNT follow the bus; STATUS.err_st (a counter at or
//!   above ERR_WARN_LIMIT) and STATUS.bus_off follow the bus state, and a
//!   change of either latches `err_int`; entering or leaving error-passive
//!   latches `err_passive`.
//! - Bus-off sets MODE.reset_mode and drops a queued frame. Recovery
//!   (ISO 11898-1 128 × 11 recessive bits) is counted once firmware clears
//!   MODE.reset_mode again, as ESP-IDF's `twai_initiate_recovery` does.
//! - Received frames pass the PeliCAN acceptance filter (single or dual
//!   filter, MODE bit 3) before they enter the RX FIFO.
//!
//! Not modelled in timed mode: listen-only (treated as off the bus — it
//! neither receives nor acknowledges, as bxCAN silent mode), the medium's
//! TEC increment for a self-test frame without ACK, ARB_LOST_CAP and
//! ERR_CODE_CAP (read 0).
//!
//! ## Interrupt source
//!
//! Level-sensitive: while any interrupt bit is also enabled, the controller
//! drives its interrupt-matrix source (`ETS_TWAI_INTR_SOURCE` = 37 on the
//! S3, 25 on the C3, `ETS_CAN_INTR_SOURCE` = 45 on the classic ESP32). Under
//! the event scheduler the level is exported through
//! [`Peripheral::matrix_irq_sources_into`], and a one-cycle event chain is
//! held while it is asserted so the matrix re-derives it and drops it when
//! firmware clears the latches or releases the last received frame.

use std::cell::Cell;
use std::collections::VecDeque;

use crate::network::timed_can::{CanErrorState, CanNodePoll, CanNodeUpdate, CanTxOutcome};
use crate::network::CanFrame;
use crate::{CycleClock, Peripheral, PeripheralTickResult, SimResult};

// ── MODE (0x00) bits ──
const MODE_RESET: u32 = 1 << 0;
const MODE_LISTEN_ONLY: u32 = 1 << 1;
const MODE_SELF_TEST: u32 = 1 << 2;
const MODE_ACCEPTANCE_FILTER: u32 = 1 << 3;
const MODE_MASK: u32 = MODE_RESET | MODE_LISTEN_ONLY | MODE_SELF_TEST | MODE_ACCEPTANCE_FILTER;

// ── CMD (0x04) bits ──
const CMD_TX_REQ: u32 = 1 << 0;
const CMD_ABORT_TX: u32 = 1 << 1;
const CMD_RELEASE_RX_BUF: u32 = 1 << 2;
const CMD_CLEAR_DATA_OVERRUN: u32 = 1 << 3;
const CMD_SELF_RX_REQ: u32 = 1 << 4;

// ── STATUS (0x08) bits ──
const STATUS_RX_BUF: u32 = 1 << 0;
const STATUS_DATA_OVERRUN: u32 = 1 << 1;
const STATUS_TX_BUF: u32 = 1 << 2;
const STATUS_TX_COMPLETE: u32 = 1 << 3;
const STATUS_ERR_ST: u32 = 1 << 6;
const STATUS_BUS_OFF: u32 = 1 << 7;

// ── INTERRUPT (0x0C) / INTERRUPT_ENABLE (0x10) bits (shared positions) ──
const INT_RX: u32 = 1 << 0;
const INT_TX: u32 = 1 << 1;
const INT_ERR: u32 = 1 << 2;
const INT_DATA_OVERRUN: u32 = 1 << 3;
const INT_ERR_PASSIVE: u32 = 1 << 5;
const INT_ARB_LOST: u32 = 1 << 6;
const INT_BUS_ERR: u32 = 1 << 7;
/// All interrupt bits that physically exist (reserved bit 4 masked off).
const INT_MASK: u32 = 0b1110_1111;
/// Classic ESP32 (rev 2+): INTERRUPT_ENABLE bit 4 is BRP_DIV.
const INT_ENA_BRP_DIV: u32 = 1 << 4;

/// TWAI module clock: the 80 MHz APB clock on every ESP32 family.
pub const TWAI_CLOCK_HZ: u64 = 80_000_000;
/// SJA1000 RX FIFO size, bytes.
const RX_FIFO_BYTES: usize = 64;
/// PeliCAN frame buffer length: frame information, 4 identifier bytes, 8 data.
const FRAME_LEN: usize = 13;

type FrameBuf = [u8; FRAME_LEN];

/// Which ESP32 family's TWAI register file (see the module docs).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum TwaiVariant {
    /// Classic ESP32: BRP is BUS_TIMING_0[5:0], INT_ENA bit 4 is BRP_DIV.
    Esp32,
    /// ESP32-S2/S3/C3/C6: BRP is BUS_TIMING_0[13:0].
    Esp32s3,
}

/// A frame queued for a timed bus.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct PendingTx {
    /// Monotonic handle returned by the bus in [`CanNodeUpdate::tx`].
    tag: u32,
    frame: FrameBuf,
    requested_cycle: u64,
    /// `self_rx_req`: the frame also enters the local RX FIFO.
    self_rx: bool,
    /// `tx_req | abort_tx`: no retransmission.
    single_shot: bool,
}

/// Encode `frame` into the PeliCAN 13-byte layout.
pub fn encode_frame(frame: &CanFrame) -> FrameBuf {
    let mut b = [0u8; FRAME_LEN];
    let dlc = frame.data.len().min(8);
    b[0] = (u8::from(frame.extended) << 7) | (u8::from(frame.remote) << 6) | dlc as u8;
    let data_at = if frame.extended {
        let id = frame.id & 0x1FFF_FFFF;
        b[1] = (id >> 21) as u8;
        b[2] = (id >> 13) as u8;
        b[3] = (id >> 5) as u8;
        b[4] = ((id & 0x1F) << 3) as u8;
        5
    } else {
        let id = frame.id & 0x7FF;
        b[1] = (id >> 3) as u8;
        b[2] = ((id & 0x7) << 5) as u8;
        3
    };
    if !frame.remote {
        b[data_at..data_at + dlc].copy_from_slice(&frame.data[..dlc]);
    }
    b
}

/// Decode a PeliCAN 13-byte buffer. A remote frame carries its DLC as that
/// many zero data bytes, as the timed bus expects.
pub fn decode_frame(b: &FrameBuf) -> CanFrame {
    let extended = b[0] & 0x80 != 0;
    let remote = b[0] & 0x40 != 0;
    let dlc = usize::from(b[0] & 0x0F).min(8);
    let (id, data_at) = if extended {
        (
            (u32::from(b[1]) << 21)
                | (u32::from(b[2]) << 13)
                | (u32::from(b[3]) << 5)
                | (u32::from(b[4]) >> 3),
            5,
        )
    } else {
        ((u32::from(b[1]) << 3) | (u32::from(b[2]) >> 5), 3)
    };
    let data = if remote {
        vec![0; dlc]
    } else {
        b[data_at..data_at + dlc].to_vec()
    };
    CanFrame {
        id,
        data,
        extended,
        fd: false,
        bitrate_switch: false,
        remote,
    }
}

/// RX FIFO bytes a frame occupies: header plus stored data bytes.
fn fifo_bytes(b: &FrameBuf) -> usize {
    let header = if b[0] & 0x80 != 0 { 5 } else { 3 };
    let data = if b[0] & 0x40 != 0 {
        0
    } else {
        usize::from(b[0] & 0x0F).min(8)
    };
    header + data
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub struct Esp32s3Twai {
    /// Interrupt-matrix source ID this controller drives.
    source_id: u32,
    variant: TwaiVariant,

    // ── Round-tripped config registers ──
    /// MODE (0x00). Powers up with reset_mode (bit0) set.
    mode: u32,
    /// INTERRUPT_ENABLE (0x10). Gates which latched bits emit an IRQ.
    int_enable: u32,
    /// BUS_TIMING_0 (0x18).
    bus_timing_0: u32,
    /// BUS_TIMING_1 (0x1C).
    bus_timing_1: u32,
    /// ERR_WARN_LIMIT (0x34).
    err_warn_limit: u32,
    /// RX_ERR_CNT (0x38).
    rx_err_cnt: u32,
    /// TX_ERR_CNT (0x3C).
    tx_err_cnt: u32,
    /// CLOCK_DIVIDER (0x7C).
    clock_divider: u32,
    /// 0x40..0x70 in reset mode: ACR0..3, AMR0..3 and five spare bytes.
    filter_regs: FrameBuf,
    /// 0x40..0x70 written in operating mode: the TX buffer.
    tx_buf: FrameBuf,
    /// Received frames; the head is what 0x40..0x70 read in operating mode.
    rx_fifo: VecDeque<FrameBuf>,

    // ── STATUS (0x08) ──
    status: u32,

    /// Latched interrupt bits other than RX (INTERRUPT, 0x0C). Read-and-clear
    /// via interior mutability since `Peripheral::read` is `&self`.
    int_latch: Cell<u32>,

    // ── Timed CAN bus (see the module docs) ──
    timed: bool,
    pending_tx: Option<PendingTx>,
    next_tag: u32,
    error_passive: bool,
    bus_off: bool,
    /// Cycle from which bus-off recovery counts (firmware left reset mode).
    recovery_armed: Option<u64>,
    /// A one-cycle event chain holds the asserted IRQ level.
    #[serde(skip)]
    chain_live: bool,

    /// Bus-published cycle clock (walk-free level export).
    #[serde(skip)]
    clock: Option<CycleClock>,
}

impl Esp32s3Twai {
    /// Create an S2/S3/C3/C6 TWAI controller bound to interrupt-matrix
    /// `source_id` (ETS_TWAI_INTR_SOURCE = 37 on the ESP32-S3). Seeds SJA1000
    /// reset defaults: MODE.reset_mode = 1, STATUS.tx_buf_st = 1 (TX buffer
    /// released / ready), STATUS.tx_complete = 1.
    pub fn new(source_id: u32) -> Self {
        Self::with_variant(TwaiVariant::Esp32s3, source_id)
    }

    /// Create a classic-ESP32 TWAI controller (ETS_CAN_INTR_SOURCE = 45).
    pub fn new_esp32(source_id: u32) -> Self {
        Self::with_variant(TwaiVariant::Esp32, source_id)
    }

    fn with_variant(variant: TwaiVariant, source_id: u32) -> Self {
        Self {
            source_id,
            variant,
            mode: MODE_RESET,
            int_enable: 0,
            bus_timing_0: 0,
            bus_timing_1: 0,
            err_warn_limit: 96, // SJA1000 reset default for EWL.
            rx_err_cnt: 0,
            tx_err_cnt: 0,
            clock_divider: 0,
            filter_regs: [0; FRAME_LEN],
            tx_buf: [0; FRAME_LEN],
            rx_fifo: VecDeque::new(),
            status: STATUS_TX_BUF | STATUS_TX_COMPLETE,
            int_latch: Cell::new(0),
            timed: false,
            pending_tx: None,
            next_tag: 0,
            error_passive: false,
            bus_off: false,
            recovery_armed: None,
            chain_live: false,
            clock: None,
        }
    }

    crate::cycle_clock::scheduler_mode!();

    fn now(&self) -> u64 {
        self.clock.as_ref().map_or(0, |c| c.now())
    }

    fn in_reset_mode(&self) -> bool {
        self.mode & MODE_RESET != 0
    }

    /// Baud-rate prescaler in APB cycles per time quantum.
    fn brp(&self) -> u64 {
        match self.variant {
            TwaiVariant::Esp32 => {
                let div = if self.int_enable & INT_ENA_BRP_DIV != 0 {
                    2
                } else {
                    1
                };
                2 * (u64::from(self.bus_timing_0 & 0x3F) + 1) * div
            }
            TwaiVariant::Esp32s3 => 2 * (u64::from(self.bus_timing_0 & 0x3FFF) + 1),
        }
    }

    /// APB cycles per bit: BRP × (sync + TSEG1 + TSEG2) quanta.
    fn bit_cycles(&self) -> u64 {
        let tseg1 = u64::from(self.bus_timing_1 & 0x0F) + 1;
        let tseg2 = u64::from((self.bus_timing_1 >> 4) & 0x07) + 1;
        self.brp() * (1 + tseg1 + tseg2)
    }

    /// Nominal bit rate from BUS_TIMING_0/1 and the 80 MHz APB clock.
    pub fn bitrate(&self) -> u64 {
        TWAI_CLOCK_HZ / self.bit_cycles()
    }

    fn rx_fifo_bytes(&self) -> usize {
        self.rx_fifo.iter().map(fifo_bytes).sum()
    }

    /// SJA1000 PeliCAN acceptance filter over a received frame buffer. A bit
    /// set in AMR is "don't care". Data bytes the frame does not carry
    /// (remote frame, short DLC) do not take part.
    fn accepts(&self, f: &FrameBuf) -> bool {
        let (acr, amr) = (&self.filter_regs[0..4], &self.filter_regs[4..8]);
        let hit = |byte: u8, i: usize, bits: u8| (byte ^ acr[i]) & !amr[i] & bits == 0;
        let ext = f[0] & 0x80 != 0;
        let rtr = u8::from(f[0] & 0x40 != 0);
        let dlc = usize::from(f[0] & 0x0F).min(8);
        let data = |k: usize| (rtr == 0 && dlc > k).then(|| f[3 + k]);
        let single = self.mode & MODE_ACCEPTANCE_FILTER != 0;
        match (single, ext) {
            (true, false) => {
                hit(f[1], 0, 0xFF)
                    && hit(f[2] | (rtr << 4), 1, 0xF0)
                    && data(0).is_none_or(|d| hit(d, 2, 0xFF))
                    && data(1).is_none_or(|d| hit(d, 3, 0xFF))
            }
            (true, true) => {
                hit(f[1], 0, 0xFF)
                    && hit(f[2], 1, 0xFF)
                    && hit(f[3], 2, 0xFF)
                    && hit(f[4] | (rtr << 2), 3, 0xFC)
            }
            (false, false) => {
                let id2 = f[2] | (rtr << 4);
                let first = hit(f[1], 0, 0xFF)
                    && hit(id2, 1, 0xF0)
                    && data(0).is_none_or(|d| hit(d >> 4, 1, 0x0F) && hit(d & 0x0F, 3, 0x0F));
                let second = hit(f[1], 2, 0xFF) && hit(id2, 3, 0xF0);
                first || second
            }
            (false, true) => {
                (hit(f[1], 0, 0xFF) && hit(f[2], 1, 0xFF))
                    || (hit(f[1], 2, 0xFF) && hit(f[2], 3, 0xFF))
            }
        }
    }

    /// Put a frame buffer into the RX FIFO, or flag a data overrun.
    fn receive(&mut self, frame: FrameBuf) {
        if self.rx_fifo_bytes() + fifo_bytes(&frame) > RX_FIFO_BYTES {
            self.status |= STATUS_DATA_OVERRUN;
            self.latch_int(INT_DATA_OVERRUN);
            return;
        }
        self.rx_fifo.push_back(frame);
        self.status |= STATUS_RX_BUF;
    }

    fn read_word(&self, offset: u64) -> u32 {
        match offset {
            0x00 => self.mode,
            // 0x04 CMD is write-only; reads as 0 on SJA1000.
            0x08 => self.status,
            0x0C => {
                // RX follows FIFO occupancy; only the other bits read-clear.
                let interrupts = self.interrupt_bits();
                self.int_latch.set(0);
                interrupts
            }
            0x10 => self.int_enable,
            0x18 => self.bus_timing_0,
            0x1C => self.bus_timing_1,
            0x34 => self.err_warn_limit,
            0x38 => self.rx_err_cnt,
            0x3C => self.tx_err_cnt,
            0x40..=0x70 => {
                let idx = ((offset - 0x40) / 4) as usize;
                let buf = if self.in_reset_mode() {
                    Some(&self.filter_regs)
                } else {
                    self.rx_fifo.front()
                };
                buf.map_or(0, |b| u32::from(b[idx]))
            }
            0x74 => self.rx_fifo.len() as u32 & 0x7F,
            0x7C => self.clock_divider,
            _ => {
                crate::census_reg!("esp32s3.twai:Esp32s3Twai", offset, "read");
                0
            }
        }
    }

    fn write_word(&mut self, offset: u64, value: u32) {
        let reset = self.in_reset_mode();
        match offset {
            0x00 => self.write_mode(value & MODE_MASK),
            0x04 => self.exec_command(value),
            // 0x08 STATUS is read-only.
            // 0x0C INTERRUPT is read-only (read-clears); ignore writes.
            0x10 => {
                let mask = match self.variant {
                    TwaiVariant::Esp32 => INT_MASK | INT_ENA_BRP_DIV,
                    TwaiVariant::Esp32s3 => INT_MASK,
                };
                self.int_enable = value & mask;
            }
            0x18 if reset => {
                self.bus_timing_0 = match self.variant {
                    TwaiVariant::Esp32 => value & 0xFF,
                    TwaiVariant::Esp32s3 => value & 0xFFFF,
                }
            }
            0x1C if reset => self.bus_timing_1 = value & 0xFF,
            0x34 if reset => self.err_warn_limit = value & 0xFF,
            0x38 if reset => self.rx_err_cnt = value & 0xFF,
            0x3C if reset => self.tx_err_cnt = value & 0xFF,
            // Reset-mode-only registers ignore writes in operating mode.
            0x18 | 0x1C | 0x34 | 0x38 | 0x3C => {}
            0x40..=0x70 => {
                let idx = ((offset - 0x40) / 4) as usize;
                let buf = if reset {
                    &mut self.filter_regs
                } else {
                    &mut self.tx_buf
                };
                buf[idx] = (value & 0xFF) as u8;
            }
            // 0x74 RX_MSG_CNT is read-only.
            0x7C => self.clock_divider = value & 0x1FF,
            _ => {
                crate::census_reg!("esp32s3.twai:Esp32s3Twai", offset, "write");
            }
        }
    }

    fn write_mode(&mut self, mode: u32) {
        let was_reset = self.in_reset_mode();
        self.mode = mode;
        if self.in_reset_mode() {
            self.pending_tx = None;
            self.rx_fifo.clear();
            self.status &= !(STATUS_RX_BUF | STATUS_DATA_OVERRUN);
            self.status |= STATUS_TX_BUF;
            self.int_latch.set(0);
            // The live IRQ chain must still fire once to export the drop.
        }
        // Bus-off recovery counts once firmware leaves reset mode, and
        // restarts if it re-enters it.
        if self.timed && self.bus_off {
            if self.in_reset_mode() {
                self.recovery_armed = None;
            } else if was_reset {
                self.recovery_armed = Some(self.now());
            }
        }
    }

    /// Execute a CMD (0x04) write per SJA1000 semantics.
    fn exec_command(&mut self, cmd: u32) {
        if self.timed {
            self.exec_timed_tx_command(cmd);
        } else if cmd & CMD_SELF_RX_REQ != 0 {
            // No bus: the transmission completes at once and self-reception
            // loops the frame back to RX.
            self.complete_tx();
            self.receive(self.tx_buf);
        } else if cmd & CMD_TX_REQ != 0 {
            self.complete_tx();
        }

        if !self.timed && cmd & CMD_ABORT_TX != 0 {
            // Abort a pending transmission: the controller returns to the
            // tx-buffer-available / tx-complete state without latching tx_int.
            self.status |= STATUS_TX_BUF | STATUS_TX_COMPLETE;
        }

        if cmd & CMD_RELEASE_RX_BUF != 0 {
            // Release the RX buffer: drop the FIFO head; rx_buf_st stays
            // asserted while more messages remain.
            self.rx_fifo.pop_front();
            if self.rx_fifo.is_empty() {
                self.status &= !STATUS_RX_BUF;
            }
        }

        if cmd & CMD_CLEAR_DATA_OVERRUN != 0 {
            self.status &= !STATUS_DATA_OVERRUN;
        }
    }

    /// CMD transmit bits on a timed bus (see the module docs).
    fn exec_timed_tx_command(&mut self, cmd: u32) {
        let request = cmd & (CMD_TX_REQ | CMD_SELF_RX_REQ) != 0;
        if request {
            if !self.in_reset_mode() && self.pending_tx.is_none() {
                self.pending_tx = Some(PendingTx {
                    tag: self.next_tag,
                    frame: self.tx_buf,
                    requested_cycle: self.now(),
                    self_rx: cmd & CMD_SELF_RX_REQ != 0,
                    single_shot: cmd & CMD_ABORT_TX != 0,
                });
                self.next_tag = self.next_tag.wrapping_add(1);
                self.status &= !(STATUS_TX_BUF | STATUS_TX_COMPLETE);
            }
        } else if cmd & CMD_ABORT_TX != 0 {
            self.finish_timed_tx(false);
        }
    }

    /// Mark a transmission as completed: assert tx_complete + tx_buf_st and
    /// latch tx_int.
    fn complete_tx(&mut self) {
        self.status |= STATUS_TX_COMPLETE | STATUS_TX_BUF;
        self.latch_int(INT_TX);
    }

    /// Latch read-and-clear interrupt bits. RX is derived from the FIFO.
    fn latch_int(&self, bits: u32) {
        self.int_latch
            .set(self.int_latch.get() | (bits & INT_MASK & !INT_RX));
    }

    fn interrupt_bits(&self) -> u32 {
        (self.int_latch.get() & INT_MASK & !INT_RX)
            | if self.rx_fifo.is_empty() { 0 } else { INT_RX }
    }

    fn irq_pending(&self) -> bool {
        self.interrupt_bits() & self.int_enable != 0
    }

    /// Read the interrupt register without a bus access. Clears latched flags;
    /// RX stays asserted until the FIFO is empty (SJA1000 PeliCAN §6.4.6).
    pub fn take_interrupts(&mut self) -> u32 {
        self.read_word(0x0C)
    }

    /// Put this controller on a world's timed CAN bus.
    pub fn attach_timed(&mut self) -> anyhow::Result<()> {
        if self.timed {
            anyhow::bail!("TWAI is already attached to a CAN bus");
        }
        self.timed = true;
        Ok(())
    }

    /// The controller as the timed bus needs it. The TWAI runs from the
    /// 80 MHz APB clock whatever the bus derived.
    pub fn timed_poll(&self) -> CanNodePoll {
        use crate::network::timed_can::{CanTxRequest, ISO_RECOVERY_OCCURRENCES};
        let bit_ps = (u128::from(self.bit_cycles()) * crate::network::timed_uart::PS_PER_SEC
            / u128::from(TWAI_CLOCK_HZ)) as u64;
        CanNodePoll {
            bit_ps: Some(bit_ps),
            clock_hz: TWAI_CLOCK_HZ,
            on_bus: !self.in_reset_mode() && self.mode & MODE_LISTEN_ONLY == 0 && !self.bus_off,
            fd_capable: false,
            tx: self.pending_tx.as_ref().map(|p| CanTxRequest {
                tag: p.tag,
                frame: decode_frame(&p.frame),
                requested_cycle: p.requested_cycle,
            }),
            pending_unsupported_fd_cycle: None,
            active_unsupported_fd_cycle: None,
            recovery_armed_cycle: self.recovery_armed,
            recovery_occurrences: ISO_RECOVERY_OCCURRENCES,
        }
    }

    /// Apply what the timed bus decided for this controller.
    pub fn timed_apply(&mut self, update: &CanNodeUpdate) {
        self.tx_err_cnt = u32::from(update.tec);
        self.rx_err_cnt = u32::from(update.rec);
        let ewl = self.err_warn_limit;
        let warning = self.tx_err_cnt >= ewl || self.rx_err_cnt >= ewl;
        let passive = update.state != CanErrorState::Active;
        let off = update.state == CanErrorState::BusOff;
        // EI: a change of the error status or the bus status.
        if warning != (self.status & STATUS_ERR_ST != 0) || off != self.bus_off {
            self.latch_int(INT_ERR);
        }
        if passive != self.error_passive {
            self.latch_int(INT_ERR_PASSIVE);
        }
        self.status &= !(STATUS_ERR_ST | STATUS_BUS_OFF);
        if warning {
            self.status |= STATUS_ERR_ST;
        }
        if off {
            self.status |= STATUS_BUS_OFF;
        }
        if off && !self.bus_off {
            // Bus-off: the controller enters reset mode and drops the frame.
            self.write_mode(self.mode | MODE_RESET);
            self.recovery_armed = None;
        } else if !off {
            self.recovery_armed = None;
        }
        self.error_passive = passive;
        self.bus_off = off;
        if update.lec.is_some_and(|l| l != 0) {
            self.latch_int(INT_BUS_ERR);
        }

        if let Some((tag, outcome)) = update.tx {
            if self.pending_tx.as_ref().is_some_and(|p| p.tag == tag) {
                let self_test = self.mode & MODE_SELF_TEST != 0;
                match outcome {
                    CanTxOutcome::Ok => self.finish_timed_tx(true),
                    CanTxOutcome::NoAck if self_test => self.finish_timed_tx(true),
                    CanTxOutcome::LostArbitration => {
                        self.latch_int(INT_ARB_LOST);
                        self.retry_or_drop();
                    }
                    CanTxOutcome::Error | CanTxOutcome::NoAck => {
                        self.latch_int(INT_BUS_ERR);
                        self.retry_or_drop();
                    }
                    CanTxOutcome::Unsupported => {}
                }
            }
        }
        if !self.in_reset_mode() && !self.bus_off {
            if let Some(frame) = &update.rx {
                let buf = encode_frame(frame);
                if self.accepts(&buf) {
                    self.receive(buf);
                }
            }
        }
    }

    /// End the queued transmission: release the buffer and latch tx_int;
    /// tx_complete only on success.
    fn finish_timed_tx(&mut self, ok: bool) {
        let Some(p) = self.pending_tx.take() else {
            return;
        };
        self.status |= STATUS_TX_BUF;
        if ok {
            self.status |= STATUS_TX_COMPLETE;
        } else {
            self.status &= !STATUS_TX_COMPLETE;
        }
        self.latch_int(INT_TX);
        if ok && p.self_rx && self.accepts(&p.frame) {
            self.receive(p.frame);
        }
    }

    /// A failed attempt: retried unless single-shot.
    fn retry_or_drop(&mut self) {
        if self.pending_tx.as_ref().is_some_and(|p| p.single_shot) {
            self.finish_timed_tx(false);
        }
    }
}

impl crate::network::timed_can::TimedCanController for Esp32s3Twai {
    fn attach_timed(&mut self) -> anyhow::Result<()> {
        Esp32s3Twai::attach_timed(self)
    }
    fn timed_poll(&self, _apb_clock_hz: u64) -> CanNodePoll {
        Esp32s3Twai::timed_poll(self)
    }
    fn timed_apply(&mut self, update: &CanNodeUpdate) {
        Esp32s3Twai::timed_apply(self, update)
    }
}

impl Peripheral for Esp32s3Twai {
    fn read(&self, offset: u64) -> SimResult<u8> {
        let word_off = offset & !3;
        let byte_off = (offset & 3) * 8;
        // INTERRUPT (0x0C) read-clears the non-RX latches; restrict the clearing
        // side effect to the byte access that carries the live bits (LSB).
        // For any other byte of 0x0C, return the (already-cleared) value
        // without re-triggering the clear.
        if word_off == 0x0C && byte_off != 0 {
            // Bits 8..31 are reserved/zero; never clear on a high-byte read.
            return Ok(0);
        }
        let word = self.read_word(word_off);
        Ok(((word >> byte_off) & 0xFF) as u8)
    }

    fn write(&mut self, offset: u64, value: u8) -> SimResult<()> {
        let word_off = offset & !3;
        let byte_off = (offset & 3) * 8;
        // The frame buffer bytes are 8-bit registers: their upper bytes are
        // reserved, and a read-modify-write would copy the RX FIFO head
        // (what 0x40..0x70 read in operating mode) into the TX buffer.
        if (0x40..=0x70).contains(&word_off) {
            if byte_off == 0 {
                self.write_word(word_off, u32::from(value));
            }
            return Ok(());
        }
        // Read-modify-write at word granularity, but avoid going through
        // read_word for 0x0C (which has the read-clear side effect).
        let current = match word_off {
            0x0C => self.int_latch.get(), // never cleared by a write path
            0x08 => self.status,
            0x04 => 0, // CMD reads as 0
            _ => self.read_word(word_off),
        };
        let mut word = current;
        word &= !(0xFFu32 << byte_off);
        word |= (value as u32) << byte_off;
        self.write_word(word_off, word);
        Ok(())
    }

    fn tick(&mut self) -> PeripheralTickResult {
        // Level-sensitive IRQ delivery: enabled RX FIFO occupancy or latched
        // non-RX interrupts drive the interrupt-matrix source.
        let explicit_irqs = self.irq_pending().then(|| vec![self.source_id]);
        PeripheralTickResult {
            explicit_irqs,
            ..PeripheralTickResult::default()
        }
    }

    fn has_zero_tick_cycle_cost(&self) -> bool {
        true
    }

    /// Walk-free: once the bus attaches a cycle clock under `event-scheduler`,
    /// level IRQs export via [`Self::matrix_irq_sources_into`] and the per-cycle
    /// walk is unnecessary (work settles on MMIO writes and bus updates).
    fn uses_scheduler(&self) -> bool {
        self.scheduler_mode()
    }

    fn needs_legacy_walk(&self) -> bool {
        !self.uses_scheduler()
    }

    fn attach_cycle_clock(&mut self, clock: CycleClock) {
        self.clock = Some(clock);
    }

    fn take_scheduled_events(&mut self) -> Vec<(u64, u32)> {
        // Arm the level chain when a write or a bus update raised the line;
        // delay 0 is the next cycle.
        if self.scheduler_mode() && !self.chain_live && self.irq_pending() {
            self.chain_live = true;
            vec![(0, 0)]
        } else {
            Vec::new()
        }
    }

    fn on_event(
        &mut self,
        _event_token: u32,
        _sched: &mut crate::sched::EventScheduler,
        _bus: &mut dyn crate::Bus,
    ) -> crate::sched::EventResult {
        // Each firing makes the bus re-derive the matrix level from
        // `matrix_irq_sources_into`; keep firing while it is asserted, so the
        // line drops the cycle after firmware clears the last active interrupt
        // by reading INTERRUPT, releasing the RX buffer, or entering reset.
        let active = self.scheduler_mode() && self.irq_pending();
        self.chain_live = active;
        crate::sched::EventResult {
            reschedule_delay: active.then_some(1),
            ..Default::default()
        }
    }

    fn matrix_irq_sources_into(&self, out: &mut Vec<u32>) {
        if self.irq_pending() {
            out.push(self.source_id);
        }
    }

    fn timed_can(&self) -> Option<&dyn crate::network::timed_can::TimedCanController> {
        Some(self)
    }

    fn timed_can_mut(&mut self) -> Option<&mut dyn crate::network::timed_can::TimedCanController> {
        Some(self)
    }

    fn as_any(&self) -> Option<&dyn std::any::Any> {
        Some(self)
    }

    fn as_any_mut(&mut self) -> Option<&mut dyn std::any::Any> {
        Some(self)
    }

    fn snapshot(&self) -> serde_json::Value {
        serde_json::to_value(self).unwrap_or(serde_json::Value::Null)
    }

    fn restore(&mut self, state: serde_json::Value) -> SimResult<()> {
        let restored: Self = serde_json::from_value(state).map_err(|error| {
            crate::SimulationError::NotImplemented(format!("TWAI snapshot decode: {error}"))
        })?;
        let clock = self.clock.take();
        *self = restored;
        self.clock = clock;
        Ok(())
    }

    fn runtime_snapshot(&self) -> Vec<u8> {
        bincode::serialize(self).unwrap_or_default()
    }

    fn restore_runtime_snapshot(&mut self, bytes: &[u8]) -> SimResult<()> {
        let restored: Self = bincode::deserialize(bytes).map_err(|error| {
            crate::SimulationError::NotImplemented(format!("TWAI runtime snapshot decode: {error}"))
        })?;
        let clock = self.clock.take();
        *self = restored;
        self.clock = clock;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TWAI_SOURCE: u32 = 37;

    fn write_word(t: &mut Esp32s3Twai, off: u64, val: u32) {
        t.write_u32(off, val).unwrap();
    }
    fn read_word(t: &Esp32s3Twai, off: u64) -> u32 {
        t.read_u32(off).unwrap()
    }

    #[test]
    fn reset_defaults() {
        let t = Esp32s3Twai::new(TWAI_SOURCE);
        // SJA1000 powers up in reset (config) mode.
        assert_eq!(t.mode & MODE_RESET, MODE_RESET, "reset_mode set at reset");
        // TX buffer available + tx_complete asserted out of reset.
        assert_eq!(read_word(&t, 0x08) & STATUS_TX_BUF, STATUS_TX_BUF);
        assert_eq!(read_word(&t, 0x08) & STATUS_TX_COMPLETE, STATUS_TX_COMPLETE);
        assert_eq!(read_word(&t, 0x0C), 0, "no interrupts latched at reset");
    }

    #[test]
    fn mode_round_trip_config_vs_operating() {
        let mut t = Esp32s3Twai::new(TWAI_SOURCE);
        // Enter operating mode: clear reset_mode, set listen_only + self_test.
        write_word(&mut t, 0x00, MODE_LISTEN_ONLY | MODE_SELF_TEST);
        let m = read_word(&t, 0x00);
        assert_eq!(m & MODE_RESET, 0, "reset_mode cleared → operating mode");
        assert_eq!(m & MODE_LISTEN_ONLY, MODE_LISTEN_ONLY);
        assert_eq!(m & MODE_SELF_TEST, MODE_SELF_TEST);
        // Re-enter config mode.
        write_word(&mut t, 0x00, MODE_RESET);
        assert_eq!(read_word(&t, 0x00), MODE_RESET);
    }

    #[test]
    fn bus_timing_round_trip() {
        let mut t = Esp32s3Twai::new(TWAI_SOURCE);
        // BTR0: brp=0x1FF, sjw=3 → bits[12:0]=0x1FF, bits[15:14]=3.
        let btr0 = 0x01FF | (0b11 << 14);
        write_word(&mut t, 0x18, btr0);
        assert_eq!(read_word(&t, 0x18), btr0);
        // BTR1: tseg1=0xC, tseg2=0x5, sam=1.
        let btr1 = 0x0C | (0x5 << 4) | (1 << 7);
        write_word(&mut t, 0x1C, btr1);
        assert_eq!(read_word(&t, 0x1C), btr1);
    }

    #[test]
    fn error_counters_and_clock_divider_round_trip() {
        let mut t = Esp32s3Twai::new(TWAI_SOURCE);
        write_word(&mut t, 0x38, 0x55); // RX_ERR_CNT
        write_word(&mut t, 0x3C, 0xAA); // TX_ERR_CNT
        write_word(&mut t, 0x34, 0x7F); // ERR_WARN_LIMIT
        write_word(&mut t, 0x7C, 0x1FF); // CLOCK_DIVIDER (cd + clkout en)
        assert_eq!(read_word(&t, 0x38), 0x55);
        assert_eq!(read_word(&t, 0x3C), 0xAA);
        assert_eq!(read_word(&t, 0x34), 0x7F);
        assert_eq!(read_word(&t, 0x7C), 0x1FF);
    }

    #[test]
    fn tx_buffer_round_trip() {
        let mut t = Esp32s3Twai::new(TWAI_SOURCE);
        for i in 0..13u64 {
            write_word(&mut t, 0x40 + i * 4, (0x10 + i) as u32);
        }
        for i in 0..13u64 {
            assert_eq!(read_word(&t, 0x40 + i * 4), (0x10 + i) as u32);
        }
    }

    #[test]
    fn tx_req_completes_and_latches_tx_int() {
        let mut t = Esp32s3Twai::new(TWAI_SOURCE);
        // Clear tx_complete first to observe it being re-asserted.
        t.status &= !STATUS_TX_COMPLETE;
        write_word(&mut t, 0x04, CMD_TX_REQ);
        let st = read_word(&t, 0x08);
        assert_eq!(
            st & STATUS_TX_COMPLETE,
            STATUS_TX_COMPLETE,
            "tx_complete set"
        );
        assert_eq!(st & STATUS_TX_BUF, STATUS_TX_BUF, "tx_buf_st set");
        // tx_int latched (peek without read-clear via the Cell).
        assert_eq!(t.int_latch.get() & INT_TX, INT_TX, "tx_int latched");
    }

    #[test]
    fn interrupt_register_read_and_clear() {
        let mut t = Esp32s3Twai::new(TWAI_SOURCE);
        write_word(&mut t, 0x04, CMD_TX_REQ); // latches tx_int
                                              // First read returns the latched bit...
        assert_eq!(
            read_word(&t, 0x0C) & INT_TX,
            INT_TX,
            "INTERRUPT returns latched"
        );
        // ...and clears it.
        assert_eq!(read_word(&t, 0x0C), 0, "read-and-clear cleared the latch");
    }

    #[test]
    fn byte_read_of_interrupt_clears_via_lsb_only() {
        let mut t = Esp32s3Twai::new(TWAI_SOURCE);
        write_word(&mut t, 0x04, CMD_TX_REQ);
        // High byte read must NOT clear the latch.
        assert_eq!(t.read(0x0F).unwrap(), 0);
        assert_eq!(
            t.int_latch.get() & INT_TX,
            INT_TX,
            "high-byte read preserved latch"
        );
        // LSB read clears.
        assert_eq!(t.read(0x0C).unwrap() & 0x02, 0x02);
        assert_eq!(t.int_latch.get(), 0, "LSB read cleared latch");
    }

    #[test]
    fn source_emitted_while_enabled_int_asserts() {
        let mut t = Esp32s3Twai::new(TWAI_SOURCE);
        // Enable TX interrupt.
        write_word(&mut t, 0x10, INT_TX);
        // Before any latch → no IRQ.
        assert!(t.tick().explicit_irqs.is_none());
        // Latch tx_int via a transmit request.
        write_word(&mut t, 0x04, CMD_TX_REQ);
        let r = t.tick();
        assert_eq!(r.explicit_irqs.as_deref(), Some(&[TWAI_SOURCE][..]));
        // Level-sensitive: stays asserted on the next tick while latched+enabled.
        assert_eq!(t.tick().explicit_irqs.as_deref(), Some(&[TWAI_SOURCE][..]));
        // Reading INTERRUPT clears the latch → IRQ de-asserts.
        let _ = read_word(&t, 0x0C);
        assert!(
            t.tick().explicit_irqs.is_none(),
            "IRQ de-asserts after read-clear"
        );
    }

    #[test]
    fn int_enable_gates_emission() {
        let mut t = Esp32s3Twai::new(TWAI_SOURCE);
        // Latch tx_int but leave INTERRUPT_ENABLE = 0.
        write_word(&mut t, 0x04, CMD_TX_REQ);
        assert!(
            t.tick().explicit_irqs.is_none(),
            "disabled int does not emit"
        );
        // Latch persists (not read yet); enabling it now emits.
        write_word(&mut t, 0x10, INT_TX);
        assert_eq!(t.tick().explicit_irqs.as_deref(), Some(&[TWAI_SOURCE][..]));
    }

    #[test]
    fn self_rx_req_asserts_rx_and_bumps_counter() {
        let mut t = Esp32s3Twai::new(TWAI_SOURCE);
        write_word(&mut t, 0x04, CMD_SELF_RX_REQ);
        assert_eq!(read_word(&t, 0x08) & STATUS_RX_BUF, STATUS_RX_BUF);
        assert_eq!(read_word(&t, 0x74), 1, "rx message counter bumped");
        // TX latches; RX follows FIFO occupancy and survives the read.
        assert_eq!(read_word(&t, 0x0C), INT_TX | INT_RX);
        assert_eq!(read_word(&t, 0x0C), INT_RX);
        // Release the RX buffer clears rx_buf_st and decrements the counter.
        write_word(&mut t, 0x04, CMD_RELEASE_RX_BUF);
        assert_eq!(read_word(&t, 0x08) & STATUS_RX_BUF, 0);
        assert_eq!(read_word(&t, 0x74), 0);
        assert_eq!(read_word(&t, 0x0C), 0);
    }

    #[test]
    fn clear_data_overrun_clears_status() {
        let mut t = Esp32s3Twai::new(TWAI_SOURCE);
        t.status |= STATUS_DATA_OVERRUN;
        write_word(&mut t, 0x04, CMD_CLEAR_DATA_OVERRUN);
        assert_eq!(read_word(&t, 0x08) & STATUS_DATA_OVERRUN, 0);
    }

    // ── Bit timing ──

    /// TWAI_TIMING_CONFIG_500KBITS(): brp 8, tseg1 15, tseg2 4.
    const BT0_500K: u32 = 3;
    const BT1_500K: u32 = (3 << 4) | 14;
    /// TWAI_TIMING_CONFIG_1MBITS(): brp 4, tseg1 15, tseg2 4.
    const BT0_1M: u32 = 1;

    fn timed_twai(bt0: u32, bt1: u32) -> Esp32s3Twai {
        let mut t = Esp32s3Twai::new(TWAI_SOURCE);
        write_word(&mut t, 0x18, bt0);
        write_word(&mut t, 0x1C, bt1);
        // ESP-IDF TWAI_FILTER_CONFIG_ACCEPT_ALL(): ACR 0, AMR all ones, single.
        for i in 0..4u64 {
            write_word(&mut t, 0x50 + i * 4, 0xFF);
        }
        write_word(&mut t, 0x00, MODE_RESET | MODE_ACCEPTANCE_FILTER);
        t.attach_timed().unwrap();
        write_word(&mut t, 0x00, MODE_ACCEPTANCE_FILTER);
        t
    }

    fn update(tx: Option<(u32, CanTxOutcome)>, rx: Option<CanFrame>) -> CanNodeUpdate {
        CanNodeUpdate {
            tx,
            rx,
            tec: 0,
            rec: 0,
            state: CanErrorState::Active,
            lec: None,
        }
    }

    fn std_frame(id: u32, data: &[u8]) -> CanFrame {
        CanFrame {
            id,
            data: data.to_vec(),
            extended: false,
            fd: false,
            bitrate_switch: false,
            remote: false,
        }
    }

    fn load_tx(t: &mut Esp32s3Twai, frame: &CanFrame) {
        for (i, b) in encode_frame(frame).iter().enumerate() {
            write_word(t, 0x40 + i as u64 * 4, u32::from(*b));
        }
    }

    fn read_rx_head(t: &Esp32s3Twai) -> CanFrame {
        decode_frame(&std::array::from_fn(|i| {
            read_word(t, 0x40 + i as u64 * 4) as u8
        }))
    }

    #[test]
    fn bitrate_from_bus_timing_500k_and_1m() {
        let t = timed_twai(BT0_500K, BT1_500K);
        assert_eq!(t.bitrate(), 500_000);
        let poll = t.timed_poll();
        assert_eq!(poll.bit_ps, Some(2_000_000), "2 µs bit");
        assert_eq!(poll.clock_hz, 80_000_000);
        assert_eq!(timed_twai(BT0_1M, BT1_500K).bitrate(), 1_000_000);
        // The S3/C3 prescaler field is 14 bits wide; INT_ENA bit 4 is reserved.
        let mut wide = Esp32s3Twai::new(TWAI_SOURCE);
        write_word(&mut wide, 0x18, 0x3FFF);
        write_word(&mut wide, 0x10, 0xFF);
        assert_eq!(wide.brp(), 2 * 0x4000);
        assert_eq!(read_word(&wide, 0x10), INT_MASK);
    }

    #[test]
    fn bus_timing_writes_need_reset_mode() {
        let mut t = Esp32s3Twai::new(TWAI_SOURCE);
        write_word(&mut t, 0x18, BT0_500K);
        write_word(&mut t, 0x00, 0);
        write_word(&mut t, 0x18, 0x55);
        write_word(&mut t, 0x3C, 0x22);
        assert_eq!(read_word(&t, 0x18), BT0_500K);
        assert_eq!(read_word(&t, 0x3C), 0);
    }

    // ── Frame layout ──

    #[test]
    fn standard_frame_encodes_to_the_pelican_layout_and_back() {
        let f = std_frame(0x123, &[0xA5, 0x5A, 0x01]);
        let b = encode_frame(&f);
        assert_eq!(&b[..6], &[0x03, 0x24, 0x60, 0xA5, 0x5A, 0x01]);
        assert_eq!(decode_frame(&b), f);
    }

    #[test]
    fn extended_frame_encodes_to_the_pelican_layout_and_back() {
        let f = CanFrame {
            extended: true,
            ..std_frame(0x1ABC_DEF5, &[1, 2, 3, 4, 5, 6, 7, 8])
        };
        let b = encode_frame(&f);
        let id = 0x1ABC_DEF5u32;
        assert_eq!(
            &b[..5],
            &[
                0x88,
                (id >> 21) as u8,
                (id >> 13) as u8,
                (id >> 5) as u8,
                ((id & 0x1F) << 3) as u8
            ]
        );
        assert_eq!(&b[5..13], &[1, 2, 3, 4, 5, 6, 7, 8]);
        assert_eq!(decode_frame(&b), f);
        // A remote frame keeps its DLC and stores no data bytes.
        let r = CanFrame {
            remote: true,
            ..std_frame(0x7FF, &[0; 4])
        };
        let rb = encode_frame(&r);
        assert_eq!(rb[0], 0x44);
        assert_eq!(decode_frame(&rb), r);
        assert_eq!(fifo_bytes(&rb), 3);
    }

    // ── Acceptance filter ──

    #[test]
    fn acceptance_filter_single_and_dual_modes() {
        let mut t = Esp32s3Twai::new(TWAI_SOURCE);
        // Single filter, exact standard ID 0x123 and RTR (data bytes do not matter).
        let code = encode_frame(&std_frame(0x123, &[]));
        let acr = [code[1], code[2], 0, 0];
        let amr: [u8; 4] = [0x00, 0x0F, 0xFF, 0xFF];
        for i in 0..4 {
            write_word(&mut t, 0x40 + i as u64 * 4, u32::from(acr[i]));
            write_word(&mut t, 0x50 + i as u64 * 4, u32::from(amr[i]));
        }
        write_word(&mut t, 0x00, MODE_RESET | MODE_ACCEPTANCE_FILTER);
        assert!(t.accepts(&encode_frame(&std_frame(0x123, &[9]))));
        assert!(!t.accepts(&encode_frame(&std_frame(0x124, &[9]))));
        // The RTR bit takes part unless masked.
        let remote = CanFrame {
            remote: true,
            ..std_frame(0x123, &[])
        };
        assert!(!t.accepts(&encode_frame(&remote)));
        // Dual filter, extended: either ACR0/1 or ACR2/3 matches ID.28..13.
        let e = |id| {
            encode_frame(&CanFrame {
                extended: true,
                ..std_frame(id, &[])
            })
        };
        let (a, b) = (e(0x1000_0000), e(0x0200_0000));
        for (i, v) in [a[1], a[2], b[1], b[2], 0, 0, 0, 0].iter().enumerate() {
            write_word(&mut t, 0x40 + i as u64 * 4, u32::from(*v));
        }
        write_word(&mut t, 0x00, MODE_RESET);
        assert!(t.accepts(&e(0x1000_1FFF)), "filter 1, ID.12..0 free");
        assert!(t.accepts(&e(0x0200_0000)), "filter 2");
        assert!(!t.accepts(&e(0x0400_0000)));
    }

    // ── RX FIFO ──

    #[test]
    fn rx_fifo_queues_frames_and_release_advances_the_head() {
        let mut t = timed_twai(BT0_500K, BT1_500K);
        for id in [0x100, 0x200, 0x300] {
            t.timed_apply(&update(None, Some(std_frame(id, &[id as u8 >> 4]))));
        }
        assert_eq!(read_word(&t, 0x74), 3, "RX_MSG_CNT");
        assert_ne!(read_word(&t, 0x08) & STATUS_RX_BUF, 0);
        for id in [0x100, 0x200, 0x300] {
            assert_eq!(read_rx_head(&t), std_frame(id, &[id as u8 >> 4]));
            write_word(&mut t, 0x04, CMD_RELEASE_RX_BUF);
        }
        assert_eq!(read_word(&t, 0x74), 0);
        assert_eq!(read_word(&t, 0x08) & STATUS_RX_BUF, 0);
    }

    #[test]
    fn rx_interrupt_follows_fifo_occupancy() {
        let mut t = timed_twai(BT0_500K, BT1_500K);
        write_word(&mut t, 0x10, INT_RX);
        for id in [0x100, 0x200] {
            t.timed_apply(&update(None, Some(std_frame(id, &[1]))));
        }
        // All non-RX bits read-clear; RX survives byte, word and helper reads.
        t.latch_int(INT_MASK);
        assert_eq!(t.read(0x0F).unwrap(), 0);
        assert_eq!(t.read(0x0C).unwrap(), INT_MASK as u8);
        assert_eq!(read_word(&t, 0x0C), INT_RX);
        assert_eq!(t.take_interrupts(), INT_RX);
        assert_eq!(t.tick().explicit_irqs, Some(vec![TWAI_SOURCE]));

        write_word(&mut t, 0x04, CMD_RELEASE_RX_BUF);
        assert_eq!(read_word(&t, 0x74), 1);
        assert_eq!(read_word(&t, 0x0C), INT_RX);
        assert_eq!(t.take_interrupts(), INT_RX);
        assert_eq!(t.tick().explicit_irqs, Some(vec![TWAI_SOURCE]));

        // Releasing the last frame drops RX without an INTERRUPT read.
        write_word(&mut t, 0x04, CMD_RELEASE_RX_BUF);
        assert!(t.tick().explicit_irqs.is_none());
        assert!(t.matrix_irq_sources().is_empty());
        assert_eq!(read_word(&t, 0x0C), 0);
        assert_eq!(t.take_interrupts(), 0);
    }

    #[cfg(feature = "event-scheduler")]
    #[test]
    fn rx_irq_chain_exports_release_and_reset_drops() {
        for reset in [false, true] {
            let mut t = timed_twai(BT0_500K, BT1_500K);
            t.attach_cycle_clock(CycleClock::default());
            write_word(&mut t, 0x10, INT_RX);
            t.timed_apply(&update(None, Some(std_frame(0x100, &[1]))));
            assert_eq!(t.take_scheduled_events(), vec![(0, 0)]);
            assert!(t.take_scheduled_events().is_empty());
            let mut sched = crate::sched::EventScheduler::new();
            let mut bus = crate::bus::SystemBus::default();
            assert_eq!(
                t.on_event(0, &mut sched, &mut bus).reschedule_delay,
                Some(1)
            );
            assert_eq!(read_word(&t, 0x0C), INT_RX);
            if reset {
                write_word(&mut t, 0x00, MODE_RESET);
            } else {
                write_word(&mut t, 0x04, CMD_RELEASE_RX_BUF);
            }
            assert!(t.chain_live, "queued wake must still export the IRQ drop");
            assert!(t.matrix_irq_sources().is_empty());
            assert_eq!(t.on_event(0, &mut sched, &mut bus).reschedule_delay, None);
            assert!(!t.chain_live);
            assert!(t.take_scheduled_events().is_empty());
        }
    }

    #[test]
    fn rx_fifo_overruns_at_64_bytes() {
        let mut t = timed_twai(BT0_500K, BT1_500K);
        // Standard frames with 8 data bytes take 11 FIFO bytes: 5 fit.
        for i in 0..6u32 {
            t.timed_apply(&update(None, Some(std_frame(0x10 + i, &[0; 8]))));
        }
        assert_eq!(read_word(&t, 0x74), 5);
        assert_ne!(read_word(&t, 0x08) & STATUS_DATA_OVERRUN, 0);
        assert_ne!(t.int_latch.get() & INT_DATA_OVERRUN, 0);
        write_word(&mut t, 0x04, CMD_CLEAR_DATA_OVERRUN);
        assert_eq!(read_word(&t, 0x08) & STATUS_DATA_OVERRUN, 0);
    }

    #[test]
    fn untimed_self_reception_loops_the_tx_buffer_into_the_fifo() {
        let mut t = Esp32s3Twai::new(TWAI_SOURCE);
        write_word(&mut t, 0x00, 0);
        let f = std_frame(0x123, &[0xA5]);
        load_tx(&mut t, &f);
        write_word(&mut t, 0x04, CMD_SELF_RX_REQ);
        assert_eq!(read_rx_head(&t), f);
        assert_eq!(read_word(&t, 0x74), 1);
    }

    // ── Timed CAN bus ──

    #[test]
    fn timed_tx_waits_for_the_bus_and_latches_tx_int_on_success() {
        let mut t = timed_twai(BT0_500K, BT1_500K);
        write_word(&mut t, 0x10, INT_TX | INT_RX);
        let f = std_frame(0x321, &[0xDE, 0xAD]);
        load_tx(&mut t, &f);
        write_word(&mut t, 0x04, CMD_TX_REQ);
        let st = read_word(&t, 0x08);
        assert_eq!(st & (STATUS_TX_BUF | STATUS_TX_COMPLETE), 0, "pending");
        assert!(t.tick().explicit_irqs.is_none(), "no IRQ before the bus");
        let poll = t.timed_poll();
        assert!(poll.on_bus);
        let tx = poll.tx.expect("pending request");
        assert_eq!(tx.frame, f);
        t.timed_apply(&update(Some((tx.tag, CanTxOutcome::Ok)), None));
        let st = read_word(&t, 0x08);
        assert_eq!(
            st & (STATUS_TX_BUF | STATUS_TX_COMPLETE),
            STATUS_TX_BUF | STATUS_TX_COMPLETE
        );
        assert!(t.timed_poll().tx.is_none());
        assert_eq!(t.tick().explicit_irqs.as_deref(), Some(&[TWAI_SOURCE][..]));
        let mut sources = Vec::new();
        t.matrix_irq_sources_into(&mut sources);
        assert_eq!(sources, vec![TWAI_SOURCE]);
        assert_eq!(read_word(&t, 0x0C), INT_TX, "INTERRUPT read clears");
        assert!(t.tick().explicit_irqs.is_none());
    }

    #[test]
    fn timed_abort_releases_tx_without_marking_it_complete() {
        let mut t = timed_twai(BT0_500K, BT1_500K);
        write_word(&mut t, 0x10, INT_TX);
        load_tx(&mut t, &std_frame(0x123, &[1]));
        write_word(&mut t, 0x04, CMD_SELF_RX_REQ);
        let tag = t.timed_poll().tx.unwrap().tag;

        write_word(&mut t, 0x04, CMD_ABORT_TX);
        assert!(t.timed_poll().tx.is_none());
        assert_eq!(
            read_word(&t, 0x08) & (STATUS_TX_BUF | STATUS_TX_COMPLETE),
            STATUS_TX_BUF
        );
        assert_eq!(t.tick().explicit_irqs, Some(vec![TWAI_SOURCE]));
        assert_eq!(read_word(&t, 0x0C), INT_TX);
        assert_eq!(read_word(&t, 0x0C), 0);
        // An old bus completion cannot complete or self-receive the abort.
        t.timed_apply(&update(Some((tag, CanTxOutcome::Ok)), None));
        assert_eq!(read_word(&t, 0x08) & STATUS_TX_COMPLETE, 0);
        assert_eq!(read_word(&t, 0x74), 0);
        assert_eq!(read_word(&t, 0x0C), 0);
    }

    #[test]
    fn entering_reset_cancels_tx_and_clears_the_rx_fifo() {
        let mut t = timed_twai(BT0_500K, BT1_500K);
        write_word(&mut t, 0x10, INT_RX);
        // Fill the FIFO and overrun it before entering reset.
        for id in 0..6 {
            t.timed_apply(&update(None, Some(std_frame(id, &[0; 8]))));
        }
        assert_eq!(read_word(&t, 0x74), 5);
        assert_ne!(read_word(&t, 0x08) & STATUS_DATA_OVERRUN, 0);
        load_tx(&mut t, &std_frame(0x123, &[1]));
        write_word(&mut t, 0x04, CMD_SELF_RX_REQ);
        let tag = t.timed_poll().tx.unwrap().tag;
        assert_eq!(t.tick().explicit_irqs, Some(vec![TWAI_SOURCE]));

        write_word(&mut t, 0x00, MODE_RESET | MODE_ACCEPTANCE_FILTER);
        assert!(t.timed_poll().tx.is_none());
        assert!(!t.timed_poll().on_bus);
        assert_eq!(read_word(&t, 0x74), 0);
        assert_eq!(t.rx_fifo_bytes(), 0);
        assert_eq!(
            read_word(&t, 0x08)
                & (STATUS_RX_BUF | STATUS_DATA_OVERRUN | STATUS_TX_BUF | STATUS_TX_COMPLETE),
            STATUS_TX_BUF
        );
        assert!(t.tick().explicit_irqs.is_none());
        assert_eq!(read_word(&t, 0x0C) & INT_RX, 0);
        t.timed_apply(&update(Some((tag, CanTxOutcome::Ok)), None));
        assert_eq!(read_word(&t, 0x08) & STATUS_TX_COMPLETE, 0);
        assert_eq!(read_word(&t, 0x74), 0);

        // Leaving reset restores the whole RX capacity, with no pending TX.
        write_word(&mut t, 0x00, MODE_ACCEPTANCE_FILTER);
        assert!(t.timed_poll().tx.is_none());
        for id in 0..5 {
            t.timed_apply(&update(None, Some(std_frame(id, &[0; 8]))));
        }
        assert_eq!(read_word(&t, 0x74), 5);
        assert_eq!(read_word(&t, 0x08) & STATUS_DATA_OVERRUN, 0);
    }

    #[test]
    fn timed_failures_retry_unless_single_shot() {
        let mut t = timed_twai(BT0_500K, BT1_500K);
        load_tx(&mut t, &std_frame(0x10, &[1]));
        write_word(&mut t, 0x04, CMD_TX_REQ);
        let tag = t.timed_poll().tx.unwrap().tag;
        t.timed_apply(&update(Some((tag, CanTxOutcome::LostArbitration)), None));
        assert_eq!(t.int_latch.get() & INT_ARB_LOST, INT_ARB_LOST);
        assert!(t.timed_poll().tx.is_some(), "retransmitted");
        t.timed_apply(&update(Some((tag, CanTxOutcome::NoAck)), None));
        assert_eq!(t.int_latch.get() & INT_BUS_ERR, INT_BUS_ERR);
        assert!(t.timed_poll().tx.is_some(), "retransmitted");
        // Abort releases the buffer.
        write_word(&mut t, 0x04, CMD_ABORT_TX);
        assert!(t.timed_poll().tx.is_none());
        assert_ne!(read_word(&t, 0x08) & STATUS_TX_BUF, 0);

        // Single shot: TX_REQ | ABORT_TX gives up after one attempt.
        let _ = read_word(&t, 0x0C);
        write_word(&mut t, 0x04, CMD_TX_REQ | CMD_ABORT_TX);
        let tag = t.timed_poll().tx.unwrap().tag;
        t.timed_apply(&update(Some((tag, CanTxOutcome::Error)), None));
        assert!(t.timed_poll().tx.is_none());
        let st = read_word(&t, 0x08);
        assert_eq!(st & (STATUS_TX_BUF | STATUS_TX_COMPLETE), STATUS_TX_BUF);
        assert_eq!(read_word(&t, 0x0C), INT_TX | INT_BUS_ERR);
    }

    #[test]
    fn timed_self_test_and_self_reception() {
        let mut t = timed_twai(BT0_500K, BT1_500K);
        write_word(&mut t, 0x00, MODE_SELF_TEST | MODE_ACCEPTANCE_FILTER);
        let f = std_frame(0x55, &[7]);
        load_tx(&mut t, &f);
        write_word(&mut t, 0x04, CMD_SELF_RX_REQ);
        assert_eq!(read_word(&t, 0x74), 0, "nothing received before the bus");
        let tag = t.timed_poll().tx.unwrap().tag;
        // Alone on the bus: no ACK, which self-test mode does not need.
        t.timed_apply(&update(Some((tag, CanTxOutcome::NoAck)), None));
        assert_ne!(read_word(&t, 0x08) & STATUS_TX_COMPLETE, 0);
        assert_eq!(read_rx_head(&t), f);
        assert_eq!(read_word(&t, 0x0C) & (INT_TX | INT_RX), INT_TX | INT_RX);
    }

    #[test]
    fn timed_error_states_and_bus_off_recovery() {
        let mut t = timed_twai(BT0_500K, BT1_500K);
        let mut u = update(None, None);
        u.tec = 128;
        u.state = CanErrorState::Passive;
        u.lec = Some(crate::network::timed_can::lec::ACK);
        t.timed_apply(&u);
        assert_eq!(read_word(&t, 0x3C), 128);
        assert_ne!(read_word(&t, 0x08) & STATUS_ERR_ST, 0, "TEC >= EWL 96");
        assert_eq!(read_word(&t, 0x0C), INT_ERR | INT_ERR_PASSIVE | INT_BUS_ERR);
        load_tx(&mut t, &std_frame(0x1, &[]));
        write_word(&mut t, 0x04, CMD_TX_REQ);
        u.state = CanErrorState::BusOff;
        u.lec = None;
        t.timed_apply(&u);
        assert_ne!(read_word(&t, 0x08) & STATUS_BUS_OFF, 0);
        assert_ne!(read_word(&t, 0x00) & MODE_RESET, 0, "bus-off enters reset");
        assert!(t.timed_poll().tx.is_none(), "queued frame dropped");
        assert!(!t.timed_poll().on_bus);
        assert_eq!(t.timed_poll().recovery_armed_cycle, None);
        // ESP-IDF twai_initiate_recovery: leave reset mode.
        write_word(&mut t, 0x00, MODE_ACCEPTANCE_FILTER);
        assert_eq!(t.timed_poll().recovery_armed_cycle, Some(0));
        let _ = read_word(&t, 0x0C);
        t.timed_apply(&update(None, None));
        assert_eq!(read_word(&t, 0x08) & (STATUS_BUS_OFF | STATUS_ERR_ST), 0);
        assert_eq!(read_word(&t, 0x0C), INT_ERR | INT_ERR_PASSIVE);
        assert!(t.timed_poll().on_bus);
    }

    #[test]
    fn timed_listen_only_and_reset_mode_are_off_the_bus() {
        let mut t = timed_twai(BT0_500K, BT1_500K);
        write_word(&mut t, 0x00, MODE_LISTEN_ONLY);
        assert!(!t.timed_poll().on_bus);
        write_word(&mut t, 0x00, MODE_RESET);
        assert!(!t.timed_poll().on_bus);
        // A transmit request in reset mode is ignored.
        write_word(&mut t, 0x04, CMD_TX_REQ);
        assert!(t.timed_poll().tx.is_none());
        assert!(t.attach_timed().is_err(), "already on a bus");
    }

    #[test]
    fn runtime_snapshot_keeps_the_timed_state() {
        let mut t = timed_twai(BT0_500K, BT1_500K);
        t.timed_apply(&update(None, Some(std_frame(0x42, &[1, 2]))));
        load_tx(&mut t, &std_frame(0x43, &[]));
        write_word(&mut t, 0x04, CMD_TX_REQ);
        let mut r = Esp32s3Twai::new(TWAI_SOURCE);
        r.restore_runtime_snapshot(&t.runtime_snapshot()).unwrap();
        assert_eq!(read_rx_head(&r), std_frame(0x42, &[1, 2]));
        assert_eq!(r.timed_poll().tx.unwrap().frame, std_frame(0x43, &[]));
        assert!(r.attach_timed().is_err());
    }

    #[test]
    fn corrupt_snapshots_return_errors_without_changing_state() {
        let mut t = timed_twai(BT0_500K, BT1_500K);
        t.timed_apply(&update(None, Some(std_frame(0x42, &[1, 2]))));
        load_tx(&mut t, &std_frame(0x43, &[]));
        write_word(&mut t, 0x04, CMD_TX_REQ);
        let original = t.snapshot();
        let mut incompatible = original.clone();
        incompatible["variant"] = serde_json::json!("unknown");
        for state in [serde_json::Value::Null, serde_json::json!({}), incompatible] {
            let error = t.restore(state).unwrap_err();
            assert!(error.to_string().contains("TWAI snapshot decode"));
            assert_eq!(t.snapshot(), original);
        }
        let blob = t.runtime_snapshot();
        for bytes in [&[][..], &b"corrupt snapshot"[..], &blob[..blob.len() - 1]] {
            let error = t.restore_runtime_snapshot(bytes).unwrap_err();
            assert!(error.to_string().contains("TWAI runtime snapshot decode"));
            assert_eq!(t.snapshot(), original);
        }
    }

    #[test]
    fn restored_pending_irq_rearms_the_scheduler_chain() {
        for rx_irq in [false, true] {
            let mut t = timed_twai(BT0_500K, BT1_500K);
            t.attach_cycle_clock(CycleClock::default());
            if !t.uses_scheduler() {
                return;
            }
            write_word(&mut t, 0x10, INT_RX | INT_TX);
            if rx_irq {
                t.timed_apply(&update(None, Some(std_frame(0x42, &[1]))));
            } else {
                load_tx(&mut t, &std_frame(0x43, &[]));
                write_word(&mut t, 0x04, CMD_TX_REQ);
                let tag = t.timed_poll().tx.unwrap().tag;
                t.timed_apply(&update(Some((tag, CanTxOutcome::Ok)), None));
            }
            assert_eq!(t.take_scheduled_events(), vec![(0, 0)]);
            assert!(t.chain_live);
            assert!(t.snapshot().get("chain_live").is_none());
            for binary in [false, true] {
                let mut restored = Esp32s3Twai::new(TWAI_SOURCE);
                let clock = CycleClock::default();
                clock.publish(123);
                restored.attach_cycle_clock(clock);
                if binary {
                    restored
                        .restore_runtime_snapshot(&t.runtime_snapshot())
                        .unwrap();
                } else {
                    restored.restore(t.snapshot()).unwrap();
                }
                assert_eq!(restored.now(), 123, "restore keeps the attached clock");
                assert!(!restored.chain_live);
                assert_eq!(restored.matrix_irq_sources(), vec![TWAI_SOURCE]);
                assert_eq!(restored.take_scheduled_events(), vec![(0, 0)]);
                assert!(restored.take_scheduled_events().is_empty());
            }
        }
    }

    #[test]
    fn reset_drops_deferred_rx_and_clears_overrun_interrupt_latch() {
        let mut t = timed_twai(BT0_500K, BT1_500K);
        write_word(&mut t, 0x10, INT_RX | INT_DATA_OVERRUN);
        // Fill past 64-byte FIFO to trigger overrun + DATA_OVERRUN interrupt.
        for i in 0..10u8 {
            t.timed_apply(&update(
                None,
                Some(std_frame(0x100 + u32::from(i), &[i; 8])),
            ));
        }
        assert_ne!(t.status & STATUS_DATA_OVERRUN, 0);
        assert_ne!(t.interrupt_bits() & INT_DATA_OVERRUN, 0);

        // Entering RESET must clear RX FIFO, overrun status, AND latched IRQs.
        write_word(&mut t, 0x00, MODE_RESET);
        assert_eq!(read_word(&t, 0x74), 0, "FIFO cleared on reset");
        assert_eq!(read_word(&t, 0x08) & STATUS_DATA_OVERRUN, 0);
        assert_eq!(t.interrupt_bits(), 0, "reset clears interrupt latches");
        assert!(t.matrix_irq_sources().is_empty());

        // A deferred in-flight RX arriving while in RESET must be dropped.
        t.timed_apply(&update(None, Some(std_frame(0x200, &[0xAA, 0xBB]))));
        assert_eq!(read_word(&t, 0x74), 0, "deferred RX dropped in reset");
        assert_eq!(t.interrupt_bits(), 0, "no RX_INT while in reset");
        assert!(t.matrix_irq_sources().is_empty());
    }
}
