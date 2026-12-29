//! TI CC2538 2.4-GHz IEEE 802.15.4 RF core (`0x4008_8000`). Alone, a radio
//! in an empty channel; on a shared [`Ieee802154AirBus`] (a world's 802.15.4
//! medium), a transceiver that sends and receives frames.
//!
//! Source: SWRU319C §23 "Radio": Table 23-9 "RFCORE_XREG Register Summary"
//! (reset values), Table 23-10 / Table 12-1 "RFCORE_SFR Register Summary",
//! §23.9.1 RX control (`RXENABLE`), §23.9.2 RX state timing, §23.10 TX,
//! Figure 23-18 "Main FSM" and Table 23-4 (FSM state numbers), §23.14.9
//! command strobes; §12 for the MAC timer's `MTCTRL`.
//!
//! Window layout: `0x000-0x5FF` RAM + FFSM (FIFOs, address/PAN filter
//! registers), `0x600-0x7FF` XREG, `0x800-0x83F` SFR.
//!
//! Modelled:
//! - every XREG at its Table 23-9 reset value, stored and read back;
//! - the immediate command strobes written to `RFST`: `ISRXON` (sets
//!   `RXENABLE[7]`), `ISRFOFF` (clears `RXENABLE`, aborts TX), `ISTXON` /
//!   `ISTXONCCA` (send the TX FIFO; `FRMCTRL1.SET_RXENMASK_ON_TX` sets
//!   `RXENABLE[6]`), `ISFLUSHTX`, `ISFLUSHRX`; `RXMASKSET`/`RXMASKCLR` set and
//!   clear `RXENABLE` bits;
//! - the main FSM as `FSMSTAT0.FSM_FFCTRL_STATE`, timed from the bus cycle
//!   clock: idle 0; RX calibration 2 for the 192-µs turnaround, then SFD wait
//!   3; TX calibration 32 for 192 µs, then TX 34 for the frame (5-byte SHR +
//!   the TX FIFO, 32 µs per byte, + the 2-byte FCS when `FRMCTRL0.AUTOCRC`),
//!   then back to RX calibration if `RXENABLE != 0`, else idle;
//! - `FSMSTAT1`: `RX_ACTIVE`, `TX_ACTIVE`, `LOCK_STATUS` after calibration,
//!   and `CCA`/`SAMPLED_CCA` from the RSSI against `CCACTRL0.CCA_THR`;
//! - `RSSISTAT.RSSI_VALID` 8 symbols (128 µs) after RX is ready, and `RSSI`
//!   = the noise floor then (-100 dBm, raw `-100 + 73`; `0x80` = invalid
//!   otherwise): there is no other transmitter, so the channel is clear;
//! - `RFRND` I/Q noise bits from a fixed-seed LFSR, one step per read, so a
//!   run is reproducible;
//! - the TX FIFO as a byte count (`TXFIFOCNT`, `RFERRF.TXOVERF` past 128 B)
//!   with the last frame sent kept for inspection;
//! - `MTCTRL.STATE` follows `MTCTRL.RUN` at once.
//!
//!
//! On a shared air (attached with `attach_ieee802154_air`; SWRU319C §23.9
//! "Receive Mode", §23.9.5 frame filtering, §23.9.8 AUTOACK, §23.10 TX):
//! - `ISTXON` puts the TX FIFO's MPDU (the bytes after the length byte, plus
//!   the FCS when `FRMCTRL0.AUTOCRC`) on the air, its first bit 192 µs after
//!   the strobe;
//! - a frame from another radio on the same `FREQCTRL` channel, which started
//!   after this receiver finished its RX calibration and did not overlap this
//!   radio's own transmission, is filtered with `FRMFILT0/1` and the FFSM
//!   `PAN_ID`/`SHORT_ADDR`/`EXT_ADDR` and, if accepted, appended to the
//!   128-byte RX FIFO once its last bit has passed: length byte, MPDU, then
//!   (AUTOCRC) RSSI and `CRC_OK | correlation` instead of the FCS, Figure
//!   23-13. `RFDATA` pops it, `RXFIFOCNT`/`RXFIRST` report it, `FSMSTAT1`
//!   `FIFO`/`FIFOP` follow it (a complete frame is always in the FIFO, so
//!   `FIFOP` = `FIFO`), `ISFLUSHRX` empties it, and a frame that does not fit
//!   sets `RFERRF.RXOVERF` and is dropped;
//! - `RFIRQF0` `SFD | FIFOP | RXPKTDONE | FRAME_ACCEPTED` on reception and
//!   `RFIRQF1.TXDONE` when a transmission ends; the RF TX/RX interrupt is the
//!   level `RFIRQF0 & RFIRQM0 | RFIRQF1 & RFIRQM1`;
//! - `FSMSTAT1.SFD` while another radio's frame is on the air past its SFD,
//!   or this radio's own frame is past its SFD; `RSSI`/`CCA` see another
//!   radio's frame on the channel as a -40 dBm signal (channel busy);
//! - AUTOACK: the air sends the ACK on this radio's behalf from its published
//!   filter settings (see [`crate::peripherals::ieee802154_air`]), stamped
//!   with this radio's time; the radio counts as listening only from the end
//!   of RX calibration, and not from a TX strobe until 192 µs after its
//!   frame, so the ACK follows the frame's actual reception interval.
//!
//! NOT modelled: the CSP (`RFST` program instructions other than the
//! immediate strobes above), the MAC timer count (`MTM*`/`MTMOVF*` are
//! storage), the RF error interrupt (`RFERRF` flags are set but raise no
//! IRQ), `RFIRQF0`/`RFIRQF1` sources other than the ones listed, source
//! matching and AUTOPEND, `FIFOPCTRL` thresholds, uDMA requests (firmware
//! triggers the uDMA by software), the analog front end (`TXPOWER`/AGC are
//! storage) and calibration failures. Alone (no air), nothing is received and
//! a sent frame goes nowhere.

use super::{lane_merge, lane_read};
use crate::peripherals::ieee802154_air::{self, Ieee802154AirBus, RxFilter};
use crate::{Bus, CycleClock, Peripheral, SimResult};
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;

/// Window size (4 KiB block; the documented registers end at `0x83C`).
pub const RFCORE_SIZE: usize = 0x1000;

// FFSM local address information (Table 23-2).
const EXT_ADDR0: u64 = 0x5A8;
const PAN_ID0: u64 = 0x5C8;
const PAN_ID1: u64 = 0x5CC;
const SHORT_ADDR0: u64 = 0x5D0;
const SHORT_ADDR1: u64 = 0x5D4;
// XREG (Table 23-9), offsets in the 4-KiB window.
const FRMFILT0: u64 = 0x600;
const FRMFILT1: u64 = 0x604;
const FRMCTRL0: u64 = 0x624;
const FRMCTRL1: u64 = 0x628;
const RXENABLE: u64 = 0x62C;
const RXMASKSET: u64 = 0x630;
const RXMASKCLR: u64 = 0x634;
const FREQCTRL: u64 = 0x63C;
const FSMSTAT0: u64 = 0x648;
const FSMSTAT1: u64 = 0x64C;
const CCACTRL0: u64 = 0x658;
const RSSI: u64 = 0x660;
const RSSISTAT: u64 = 0x664;
const RXFIRST: u64 = 0x668;
const RXFIFOCNT: u64 = 0x66C;
const TXFIFOCNT: u64 = 0x670;
const RFIRQM0: u64 = 0x68C;
const RFIRQM1: u64 = 0x690;
const RFRND: u64 = 0x69C;
const FREQEST: u64 = 0x6A8;
// SFR (Table 23-10 / 12-1).
const MTCTRL: u64 = 0x804;
const RFDATA: u64 = 0x828;
const RFERRF: u64 = 0x82C;
const RFIRQF1: u64 = 0x830;
const RFIRQF0: u64 = 0x834;
const RFST: u64 = 0x838;

/// XREG reset values that are not 0 (Table 23-9).
const XREG_RESETS: &[(u64, u32)] = &[
    (0x600, 0x0D), // FRMFILT0
    (0x604, 0x78), // FRMFILT1
    (0x608, 0x07), // SRCMATCH
    (FRMCTRL0, 0x40),
    (FRMCTRL1, 0x01),
    (0x638, 0x0F), // FREQTUNE
    (0x63C, 0x0B), // FREQCTRL
    (0x640, 0xF5), // TXPOWER
    (0x644, 0x69), // TXCTRL
    (0x650, 0x40), // FIFOPCTRL
    (0x654, 0x01), // FSMCTRL
    (CCACTRL0, 0xF8),
    (0x65C, 0x1A), // CCACTRL1
    (0x6A0, 0x85), // MDMCTRL0
    (0x6A4, 0x14), // MDMCTRL1
    (0x6AC, 0x3F), // RXCTRL
    (0x6B0, 0x5A), // FSCTRL
    (0x6B4, 0x24), // FSCAL0
    (0x6BC, 0x20), // FSCAL2
    (0x6C0, 0x2A), // FSCAL3
    (0x6C4, 0x5F), // AGCCTRL0
    (0x6C8, 0x11), // AGCCTRL1
    (0x6CC, 0xFE), // AGCCTRL2
    (0x6D0, 0x2E), // AGCCTRL3
    (0x6D4, 0x10), // ADCTEST0
    (0x6D8, 0x0E), // ADCTEST1
    (0x6DC, 0x03), // ADCTEST2
    (0x6E0, 0x75), // MDMTEST0
    (0x6E4, 0x08), // MDMTEST1
    (0x6F0, 0x28), // DACTEST2
    (0x794, 0xFF), // CSPT
    (0x7E8, 0x0F), // TXFILTCFG
    (MTCTRL, 0x02),
    (RFST, 0xD0),
];
/// `CSPPROG0`-`CSPPROG23` (`0x700`-`0x75C`) reset to `0xD0`.
const CSPPROG: std::ops::RangeInclusive<u64> = 0x700..=0x75C;

const FRMCTRL0_AUTOACK: u32 = 1 << 5;
const FRMCTRL0_AUTOCRC: u32 = 1 << 6;
const FRMCTRL1_SET_RXENMASK_ON_TX: u32 = 1 << 0;
const FRMCTRL1_PENDING_OR: u32 = 1 << 2;
const FSMSTAT0_CAL_DONE: u32 = 1 << 7;
const FSMSTAT1_FIFO: u32 = 1 << 7;
const FSMSTAT1_FIFOP: u32 = 1 << 6;
const FSMSTAT1_SFD: u32 = 1 << 5;
const FSMSTAT1_CCA: u32 = 1 << 4;
const FSMSTAT1_SAMPLED_CCA: u32 = 1 << 3;
const FSMSTAT1_LOCK_STATUS: u32 = 1 << 2;
const FSMSTAT1_TX_ACTIVE: u32 = 1 << 1;
const FSMSTAT1_RX_ACTIVE: u32 = 1 << 0;
const RFERRF_TXUNDERF: u32 = 1 << 5;
const RFERRF_TXOVERF: u32 = 1 << 4;
const RFERRF_RXOVERF: u32 = 1 << 2;
const RFIRQF0_SFD: u32 = 1 << 1;
const RFIRQF0_FIFOP: u32 = 1 << 2;
const RFIRQF0_FRAME_ACCEPTED: u32 = 1 << 5;
const RFIRQF0_RXPKTDONE: u32 = 1 << 6;
const RFIRQF1_TXDONE: u32 = 1 << 1;
const MTCTRL_RUN: u32 = 1 << 0;
const MTCTRL_STATE: u32 = 1 << 2;
/// `MTCTRL` writable bits: RUN, SYNC, LATCH_MODE.
const MTCTRL_RW: u32 = 0b1011;

// Immediate command strobes (§23.14.9).
const ISRXON: u8 = 0xE3;
const ISTXON: u8 = 0xE9;
const ISTXONCCA: u8 = 0xEA;
const ISFLUSHRX: u8 = 0xED;
const ISFLUSHTX: u8 = 0xEE;
const ISRFOFF: u8 = 0xEF;

// FSM state numbers (Figure 23-18, Table 23-4).
const FSM_IDLE: u32 = 0;
const FSM_RX_CALIBRATION: u32 = 2;
const FSM_SFD_WAIT: u32 = 3;
const FSM_TX_CALIBRATION: u32 = 32;
const FSM_TX: u32 = 34;

/// RX/TX turnaround (§23.9.2) and one 802.15.4 symbol (16 µs; 32 µs per byte).
const TURNAROUND_US: u64 = 192;
const RSSI_SETTLE_US: u64 = 8 * 16;
const BYTE_US: u64 = 32;
/// SHR: 4-byte preamble + SFD.
const SHR_BYTES: u64 = 5;
const FCS_BYTES: u64 = 2;
const TXFIFO_BYTES: usize = 128;
const RXFIFO_BYTES: usize = 128;
/// RSSI of another radio's frame (a chosen strong in-range value), and the
/// correlation value appended with `CRC_OK` (a typical good-link figure).
const SIGNAL_DBM: i32 = -40;
const RX_CORRELATION: u8 = 108;
/// Noise floor reported when RSSI is valid (a chosen quiet-channel value),
/// and the RSSI register offset (§23.10.3: "with an offset of 73 dB, reading
/// an RSSI value of -10 ... means -83 dBm"; Contiki-NG `RSSI_OFFSET`).
const NOISE_FLOOR_DBM: i32 = -100;
const RSSI_OFFSET_DB: i32 = 73;
const RSSI_INVALID: u32 = 0x80;

/// Encode dBm in the signed, offset RSSI field without wrapping at its limits.
fn encode_rssi(dbm: i32) -> u8 {
    dbm.saturating_add(RSSI_OFFSET_DB)
        .clamp(i32::from(i8::MIN), i32::from(i8::MAX)) as i8 as u8
}
/// CC2538 reset SYS clock: 16-MHz HF-RC with `SYS_DIV` = 1 (Table 7-3).
pub const DEFAULT_CLOCK_HZ: u64 = 16_000_000;
const LFSR_SEED: u16 = 0xACE1;

/// One transmission: TX calibration from `start`, frame from `start` + 192 µs,
/// ending at `end`.
#[derive(Debug, Clone, Copy, serde::Serialize, serde::Deserialize)]
struct TxBurst {
    start: u64,
    end: u64,
    #[serde(default)]
    air_seq: Option<u64>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Cc2538RfCore {
    clock_hz: u64,
    regs: Vec<u32>,
    rxenable: u32,
    /// Cycle at which the current RX calibration starts.
    rx_since: u64,
    tx: Option<TxBurst>,
    /// `RFIRQF1.TXDONE` already raised for the current burst.
    tx_done_flagged: bool,
    tx_fifo: Vec<u8>,
    last_tx_frame: Vec<u8>,
    /// Received frames as Figure 23-13 lays them out; `RFDATA` reads pop.
    rx_fifo: RefCell<VecDeque<u8>>,
    lfsr: Cell<u16>,
    #[serde(skip)]
    clock: Option<CycleClock>,
    #[serde(skip)]
    air: Option<(Ieee802154AirBus, usize)>,
}

impl Cc2538RfCore {
    pub fn new(clock_hz: u64) -> Self {
        let mut regs = vec![0u32; RFCORE_SIZE / 4];
        for &(off, val) in XREG_RESETS {
            regs[(off / 4) as usize] = val;
        }
        for off in CSPPROG.step_by(4) {
            regs[(off / 4) as usize] = 0xD0;
        }
        Self {
            clock_hz: clock_hz.max(1),
            regs,
            rxenable: 0,
            rx_since: 0,
            tx: None,
            tx_done_flagged: false,
            tx_fifo: Vec::new(),
            last_tx_frame: Vec::new(),
            rx_fifo: RefCell::new(VecDeque::new()),
            lfsr: Cell::new(LFSR_SEED),
            clock: None,
            air: None,
        }
    }

    /// The last frame `ISTXON` sent (TX FIFO contents: PHR length byte then
    /// the PSDU without the hardware FCS).
    pub fn last_tx_frame(&self) -> &[u8] {
        &self.last_tx_frame
    }

    fn reg(&self, off: u64) -> u32 {
        self.regs[(off / 4) as usize]
    }

    fn now(&self) -> u64 {
        self.clock.as_ref().map_or(0, CycleClock::now)
    }

    /// `cycles` of this radio's clock in ns of world time.
    fn ns(&self, cycles: u64) -> u64 {
        (u128::from(cycles) * 1_000_000_000 / u128::from(self.clock_hz)) as u64
    }

    fn channel(&self) -> u32 {
        self.reg(FREQCTRL) & 0x7F
    }

    /// This radio's receive settings as the air needs them for AUTOACK.
    fn rx_filter(&self) -> RxFilter {
        let f0 = self.reg(FRMFILT0);
        let mut ext = [0u8; 8];
        for (i, b) in ext.iter_mut().enumerate() {
            *b = self.reg(EXT_ADDR0 + 4 * i as u64) as u8;
        }
        RxFilter {
            listening: self.rxenable != 0,
            channel: self.channel(),
            frame_filter: f0 & 1 != 0,
            pan_coordinator: f0 & 2 != 0,
            max_frame_version: ((f0 >> 2) & 3) as u8,
            fcf_reserved_mask: ((f0 >> 4) & 7) as u8,
            // FRMFILT1 ACCEPT_FT_0..3 at bits 3..6; ACCEPT_FT_4TO7 is not
            // modelled (reserved frame types are always rejected).
            accept_types: ((self.reg(FRMFILT1) >> 3) & 0xF) as u8,
            autoack: self.reg(FRMCTRL0) & FRMCTRL0_AUTOACK != 0,
            ack_pending: self.reg(FRMCTRL1) & FRMCTRL1_PENDING_OR != 0,
            pan_id: (self.reg(PAN_ID0) & 0xFF | (self.reg(PAN_ID1) & 0xFF) << 8) as u16,
            short_addr: (self.reg(SHORT_ADDR0) & 0xFF | (self.reg(SHORT_ADDR1) & 0xFF) << 8) as u16,
            ext_addr: ext,
        }
    }

    /// Publish the receive settings at this radio's time: listening only
    /// once a first bit can be detected (RX calibration done and not
    /// transmitting), so AUTOACK follows the actual reception interval.
    fn publish_filter(&self) {
        if let Some((air, node)) = &self.air {
            let now = self.now();
            let mut f = self.rx_filter();
            let ready = self.rx_ready_cycle();
            f.listening = ready.is_some_and(|r| r <= now);
            air.set_filter_at(*node, &f, self.ns(now));
            if let Some(ready) = ready.filter(|&r| r > now) {
                f.listening = true;
                air.set_filter_at(*node, &f, self.ns(ready));
            }
        }
    }

    /// Level of the RF TX/RX interrupt.
    fn irq_level(&self) -> bool {
        (self.reg(RFIRQF0) & self.reg(RFIRQM0)) | (self.reg(RFIRQF1) & self.reg(RFIRQM1)) != 0
    }

    /// Cycle from which a frame's first bit can be detected: RX on, the 192-µs
    /// calibration done, and after this radio's own burst.
    fn rx_ready_cycle(&self) -> Option<u64> {
        if self.rxenable == 0 {
            return None;
        }
        let start = match self.tx {
            Some(b) => self.rx_since.max(b.end),
            None => self.rx_since,
        };
        Some(start + self.cycles(TURNAROUND_US))
    }

    /// Take the frames whose last bit has passed and queue the accepted ones.
    fn receive(&mut self, now: u64) {
        let Some((air, node)) = self.air.clone() else {
            return;
        };
        let frames = air.take_received_heard(node, 0, self.ns(now));
        if frames.is_empty() {
            return;
        }
        // RX already off: frames that ended while it was on were taken then.
        if self.rxenable == 0 {
            return;
        }
        for (f, heard) in frames {
            // The published settings over the whole frame: RX calibrated, not
            // transmitting, on the channel and accepting, as for AUTOACK.
            // Decided as the frame is consumed, while the air keeps them.
            if !heard {
                continue;
            }
            let mut fifo = self.rx_fifo.borrow_mut();
            if fifo.len() + 1 + f.mpdu.len() > RXFIFO_BYTES {
                self.regs[(RFERRF / 4) as usize] |= RFERRF_RXOVERF;
                continue;
            }
            let n = f.mpdu.len();
            fifo.push_back(n as u8);
            fifo.extend(&f.mpdu[..n.saturating_sub(2)]);
            if self.reg(FRMCTRL0) & FRMCTRL0_AUTOCRC != 0 {
                let (body, tail) = f.mpdu.split_at(n.saturating_sub(2));
                let crc_ok = tail.len() == 2
                    && ieee802154_air::fcs(body) == u16::from_le_bytes([tail[0], tail[1]]);
                let power_dbm = air
                    .link_rx_power_dbm_at(f.source, node, f.start_ns)
                    .unwrap_or(SIGNAL_DBM);
                fifo.push_back(encode_rssi(power_dbm));
                fifo.push_back(if crc_ok { 0x80 } else { 0 } | RX_CORRELATION);
            } else {
                fifo.extend(&f.mpdu[n.saturating_sub(2)..]);
            }
            drop(fifo);
            self.regs[(RFIRQF0 / 4) as usize] |=
                RFIRQF0_SFD | RFIRQF0_FIFOP | RFIRQF0_FRAME_ACCEPTED | RFIRQF0_RXPKTDONE;
        }
    }

    /// Frames that ended while RX was on stay in the RX FIFO after RX turns
    /// off. Take them before `RXENABLE` becomes `remaining`, so that the air
    /// can release later frames for this sleeping radio.
    fn receive_before_rx_off(&mut self, remaining: u32) {
        if self.rxenable != 0 && remaining == 0 {
            self.receive(self.now());
        }
    }

    /// `us` microseconds in CPU cycles. With no cycle clock attached, time
    /// does not advance, so every delay collapses to 0 and transitions are
    /// immediate.
    fn cycles(&self, us: u64) -> u64 {
        if self.clock.is_none() {
            return 0;
        }
        (u128::from(us) * u128::from(self.clock_hz)).div_ceil(1_000_000) as u64
    }

    /// The burst still on the air at `now`, if any.
    fn tx_at(&self, now: u64) -> Option<TxBurst> {
        self.tx.filter(|b| now < b.end)
    }

    /// When the receiver's current calibration started, if RX is on at `now`
    /// (a burst still on the air holds RX off; RX recalibrates after it).
    fn rx_start_at(&self, now: u64) -> Option<u64> {
        if self.rxenable == 0 || self.tx_at(now).is_some() {
            return None;
        }
        Some(match self.tx {
            Some(b) => self.rx_since.max(b.end),
            None => self.rx_since,
        })
    }

    fn fsm_state(&self, now: u64) -> u32 {
        if let Some(b) = self.tx_at(now) {
            return if now < b.start + self.cycles(TURNAROUND_US) {
                FSM_TX_CALIBRATION
            } else {
                FSM_TX
            };
        }
        match self.rx_start_at(now) {
            Some(s) if now < s + self.cycles(TURNAROUND_US) => FSM_RX_CALIBRATION,
            Some(_) => FSM_SFD_WAIT,
            None => FSM_IDLE,
        }
    }

    fn rssi_valid(&self, now: u64) -> bool {
        self.rx_start_at(now)
            .is_some_and(|s| now >= s + self.cycles(TURNAROUND_US + RSSI_SETTLE_US))
    }

    fn rssi_raw(&self, now: u64) -> u32 {
        if self.rssi_valid(now) {
            let (ns, channel) = (self.ns(now), self.channel());
            let dbm = self.air.as_ref().map_or(NOISE_FLOOR_DBM, |(air, node)| {
                match air.on_air_rssi_dbm(*node, channel, ns) {
                    // Link budget: the summed in-band energy, independent of
                    // any CCA threshold; CCACTRL0 alone decides CCA.
                    Some(energy) => energy.max(NOISE_FLOOR_DBM),
                    // Ideal air: a fixed strong level for any carrier.
                    None if air.on_air(*node, channel, ns).is_some() => SIGNAL_DBM,
                    None => NOISE_FLOOR_DBM,
                }
            });
            encode_rssi(dbm).into()
        } else {
            RSSI_INVALID
        }
    }

    /// CCA: RSSI valid and below `CCACTRL0.CCA_THR` (both two's complement).
    fn cca(&self, now: u64) -> bool {
        self.rssi_valid(now) && (self.rssi_raw(now) as u8 as i8) < (self.reg(CCACTRL0) as u8 as i8)
    }

    fn fsmstat1(&self, now: u64) -> u32 {
        let state = self.fsm_state(now);
        let mut v = 0;
        if self.tx_at(now).is_some() {
            v |= FSMSTAT1_TX_ACTIVE;
        }
        if matches!(state, FSM_RX_CALIBRATION | FSM_SFD_WAIT) {
            v |= FSMSTAT1_RX_ACTIVE;
        }
        if matches!(state, FSM_SFD_WAIT | FSM_TX) {
            v |= FSMSTAT1_LOCK_STATUS;
        }
        if self.cca(now) {
            v |= FSMSTAT1_CCA | FSMSTAT1_SAMPLED_CCA;
        }
        if !self.rx_fifo.borrow().is_empty() {
            v |= FSMSTAT1_FIFO | FSMSTAT1_FIFOP;
        }
        let own_sfd = self
            .tx_at(now)
            .is_some_and(|b| now >= b.start + self.cycles(TURNAROUND_US + SHR_BYTES * BYTE_US));
        let rx_sfd = state == FSM_SFD_WAIT
            && self
                .air
                .as_ref()
                .is_some_and(|(air, node)| air.detects_sfd(*node, self.channel(), self.ns(now)));
        if own_sfd || rx_sfd {
            v |= FSMSTAT1_SFD;
        }
        v
    }

    /// One LFSR step (x^16 + x^14 + x^13 + x^11 + 1); the two low bits stand
    /// in for the I and Q ADC LSBs.
    fn next_rnd(&self) -> u32 {
        let x = self.lfsr.get();
        let bit = (x ^ (x >> 2) ^ (x >> 3) ^ (x >> 5)) & 1;
        let x = (x >> 1) | (bit << 15);
        self.lfsr.set(x);
        u32::from(x & 0b11)
    }

    fn read_reg(&self, off: u64) -> u32 {
        let now = self.now();
        match off {
            RXENABLE => self.rxenable,
            FSMSTAT0 => {
                let state = self.fsm_state(now);
                let cal = if state == FSM_IDLE {
                    0
                } else {
                    FSMSTAT0_CAL_DONE
                };
                cal | state
            }
            FSMSTAT1 => self.fsmstat1(now),
            RSSI => self.rssi_raw(now),
            RSSISTAT => u32::from(self.rssi_valid(now)),
            TXFIFOCNT => self.tx_fifo.len() as u32,
            RXFIFOCNT => self.rx_fifo.borrow().len() as u32,
            RXFIRST => self.rx_fifo.borrow().front().copied().map_or(0, u32::from),
            FREQEST => 0,
            RFRND => self.next_rnd(),
            MTCTRL => {
                let v = self.reg(MTCTRL);
                if v & MTCTRL_RUN != 0 {
                    v | MTCTRL_STATE
                } else {
                    v
                }
            }
            // Pops the RX FIFO (0 once empty; RX underflow is not flagged).
            RFDATA => self.rx_fifo.borrow_mut().pop_front().map_or(0, u32::from),
            o if (o as usize) < RFCORE_SIZE => self.reg(o),
            _ => 0,
        }
    }

    fn start_tx(&mut self, now: u64) {
        if self.tx_fifo.is_empty() {
            self.regs[(RFERRF / 4) as usize] |= RFERRF_TXUNDERF;
            return;
        }
        let fcs = if self.reg(FRMCTRL0) & FRMCTRL0_AUTOCRC != 0 {
            FCS_BYTES
        } else {
            0
        };
        let on_air = (SHR_BYTES + self.tx_fifo.len() as u64 + fcs) * BYTE_US;
        let start = now;
        let end = start + self.cycles(TURNAROUND_US) + self.cycles(on_air);
        self.abort_tx(now);
        self.tx = Some(TxBurst {
            start,
            end,
            air_seq: None,
        });
        self.tx_done_flagged = false;
        self.last_tx_frame = self.tx_fifo.clone();
        if let Some((air, node)) = &self.air {
            // The PHR length counts the FCS; the FIFO holds the rest.
            let len = (self.tx_fifo[0] & 0x7F) as usize;
            let body_len = len.saturating_sub(fcs as usize);
            let mut mpdu: Vec<u8> = self.tx_fifo[1..].iter().take(body_len).copied().collect();
            if fcs != 0 {
                let c = ieee802154_air::fcs(&mpdu);
                mpdu.extend_from_slice(&c.to_le_bytes());
            }
            let first_bit = self.ns(start + self.cycles(TURNAROUND_US));
            let (_, seq) = air.transmit_tracked(*node, self.channel(), mpdu, first_bit);
            if let Some(tx) = &mut self.tx {
                tx.air_seq = seq;
            }
        }
        if self.reg(FRMCTRL1) & FRMCTRL1_SET_RXENMASK_ON_TX != 0 {
            self.rxenable |= 1 << 6;
        }
    }

    fn abort_tx(&mut self, now: u64) {
        if let Some(tx) = self.tx.take() {
            if now < tx.end {
                if let (Some((air, _)), Some(seq)) = (&self.air, tx.air_seq) {
                    air.abort_transmission(seq, self.ns(now));
                }
            }
        }
    }

    fn strobe(&mut self, cmd: u8) {
        let now = self.now();
        match cmd {
            ISRXON => {
                // Aborts TX and forces an RX calibration (§23.9.1).
                self.abort_tx(now);
                self.rxenable |= 1 << 7;
                self.rx_since = now;
            }
            ISTXON => self.start_tx(now),
            ISTXONCCA if self.cca(now) => self.start_tx(now),
            ISRFOFF => {
                self.receive_before_rx_off(0);
                self.rxenable = 0;
                self.abort_tx(now);
            }
            ISFLUSHTX => self.tx_fifo.clear(),
            ISFLUSHRX => self.rx_fifo.borrow_mut().clear(),
            // CSP program instructions and the other strobes: not modelled.
            _ => {}
        }
    }

    fn write_reg(&mut self, off: u64, value: u32) {
        let byte = value & 0xFF;
        match off {
            RFST => {
                self.regs[(RFST / 4) as usize] = byte;
                self.strobe(byte as u8);
            }
            RFDATA => {
                if self.tx_fifo.len() < TXFIFO_BYTES {
                    self.tx_fifo.push(byte as u8);
                } else {
                    self.regs[(RFERRF / 4) as usize] |= RFERRF_TXOVERF;
                }
            }
            RXMASKSET => self.rxenable |= byte,
            RXMASKCLR => {
                self.receive_before_rx_off(self.rxenable & !byte);
                self.rxenable &= !byte;
            }
            MTCTRL => self.regs[(MTCTRL / 4) as usize] = byte & MTCTRL_RW,
            RFIRQF0 | RFIRQF1 => self.regs[(off / 4) as usize] = byte,
            // Read-only status and computed registers.
            RXENABLE | FSMSTAT0 | FSMSTAT1 | RSSI | RSSISTAT | RXFIRST | RXFIFOCNT | TXFIFOCNT
            | RFRND | FREQEST => {}
            o if CSPPROG.contains(&o) => {}
            o if (o as usize) < RFCORE_SIZE => self.regs[(o / 4) as usize] = value,
            _ => {}
        }
    }
}

impl Default for Cc2538RfCore {
    fn default() -> Self {
        Self::new(DEFAULT_CLOCK_HZ)
    }
}

impl Peripheral for Cc2538RfCore {
    /// State is a function of the bus cycle clock, evaluated on access; it
    /// raises no IRQ, so there is nothing for the per-cycle walk to do.
    fn needs_legacy_walk(&self) -> bool {
        false
    }

    fn legacy_tick_active(&self) -> bool {
        false
    }

    fn read(&self, offset: u64) -> SimResult<u8> {
        Ok(lane_read(self.read_reg(offset & !3), offset))
    }

    fn peek(&self, offset: u64) -> Option<u8> {
        // A debugger read must not pop the RX FIFO.
        if offset & !3 == RFDATA {
            return Some(self.rx_fifo.borrow().front().copied().unwrap_or(0));
        }
        Some(lane_read(self.read_reg(offset & !3), offset))
    }

    fn write(&mut self, offset: u64, value: u8) -> SimResult<()> {
        let reg = offset & !3;
        match reg {
            // Strobes and the FIFO port act on the byte written, once.
            RFST | RFDATA if offset % 4 == 0 => self.write_reg(reg, u32::from(value)),
            RFST | RFDATA => {}
            _ => {
                let merged = lane_merge(self.read_reg(reg), offset, value);
                self.write_reg(reg, merged);
            }
        }
        if reg != RFDATA {
            self.publish_filter();
        }
        Ok(())
    }

    fn read_u32(&self, offset: u64) -> SimResult<u32> {
        Ok(self.read_reg(offset & !3))
    }

    fn write_u32(&mut self, offset: u64, value: u32) -> SimResult<()> {
        self.write_reg(offset & !3, value);
        if offset & !3 != RFDATA {
            self.publish_filter();
        }
        Ok(())
    }

    fn attach_cycle_clock(&mut self, clock: CycleClock) {
        self.clock = Some(clock);
    }

    fn attach_ieee802154_air(&mut self, air: Ieee802154AirBus) {
        self.air = air.register().map(|node| (air, node));
        self.publish_filter();
    }

    /// On an air: receive frames and raise `TXDONE` while RX is on, a burst
    /// is in flight or the RF interrupt is asserted.
    fn needs_bus_tick(&self) -> bool {
        self.air.is_some()
            && (self.rxenable != 0
                || (self.tx.is_some() && !self.tx_done_flagged)
                || self.irq_level())
    }

    /// Frames from other nodes must keep arriving while the CPU sleeps in
    /// WFI, so idle fast-forward is capped to the bus-tick poll quantum while
    /// the receiver is on.
    fn idle_poll_bus_tick(&self) -> bool {
        self.air.is_some() && self.rxenable != 0
    }

    fn tick_with_bus(&mut self, _bus: &mut dyn Bus) {
        let now = self.now();
        if let Some(b) = self.tx {
            if !self.tx_done_flagged && now >= b.end {
                self.tx_done_flagged = true;
                self.regs[(RFIRQF1 / 4) as usize] |= RFIRQF1_TXDONE;
            }
        }
        self.receive(now);
    }

    fn irq_line_level(&self) -> Option<bool> {
        self.air.as_ref().map(|_| self.irq_level())
    }

    fn on_node_reset(&mut self) {
        self.abort_tx(self.now());
        let clock = self.clock.take();
        let air = self.air.take();
        *self = Self::new(self.clock_hz);
        self.clock = clock;
        self.air = air;
        self.publish_filter();
    }

    snapshot_impl!(Cc2538RfCore, "Cc2538RfCore", keep[clock, air]);
}

#[cfg(test)]
mod tests {
    use super::*;

    const US: u64 = DEFAULT_CLOCK_HZ / 1_000_000;

    fn radio() -> (Cc2538RfCore, CycleClock) {
        let clock = CycleClock::default();
        let mut rf = Cc2538RfCore::new(DEFAULT_CLOCK_HZ);
        rf.attach_cycle_clock(clock.clone());
        (rf, clock)
    }

    fn state(rf: &Cc2538RfCore) -> u32 {
        rf.read_u32(FSMSTAT0).unwrap() & 0x3F
    }

    #[test]
    fn resets_to_table_values_and_idle() {
        let (rf, _) = radio();
        assert_eq!(rf.read_u32(FRMCTRL0).unwrap(), 0x40);
        assert_eq!(rf.read_u32(0x63C).unwrap(), 0x0B, "FREQCTRL");
        assert_eq!(rf.read_u32(CCACTRL0).unwrap(), 0xF8);
        assert_eq!(rf.read_u32(0x700).unwrap(), 0xD0, "CSPPROG0");
        assert_eq!(rf.read_u32(RFST).unwrap(), 0xD0);
        assert_eq!(rf.read_u32(MTCTRL).unwrap(), 0x02);
        assert_eq!(rf.read_u32(FSMSTAT0).unwrap(), 0);
        assert_eq!(rf.read_u32(FSMSTAT1).unwrap(), 0);
        assert_eq!(rf.read_u32(RSSI).unwrap(), RSSI_INVALID);
        assert_eq!(rf.read_u32(RSSISTAT).unwrap(), 0);
    }

    #[test]
    fn isrxon_calibrates_then_waits_for_sfd_with_a_clear_channel() {
        let (mut rf, clock) = radio();
        rf.write_u32(RFST, u32::from(ISRXON)).unwrap();
        assert_eq!(rf.read_u32(RXENABLE).unwrap(), 0x80);
        assert_eq!(state(&rf), FSM_RX_CALIBRATION);
        assert_eq!(rf.read_u32(RSSISTAT).unwrap(), 0);
        clock.publish(192 * US);
        assert_eq!(state(&rf), FSM_SFD_WAIT);
        assert_eq!(
            rf.read_u32(RSSISTAT).unwrap(),
            0,
            "RSSI settles 8 symbols later"
        );
        clock.publish((192 + 128) * US);
        assert_eq!(rf.read_u32(RSSISTAT).unwrap(), 1);
        // -100 dBm noise floor: raw -27, under the -8 (0xF8) CCA threshold.
        assert_eq!(rf.read_u32(RSSI).unwrap(), 0xE5);
        let s1 = rf.read_u32(FSMSTAT1).unwrap();
        assert_ne!(s1 & FSMSTAT1_CCA, 0);
        assert_ne!(s1 & FSMSTAT1_RX_ACTIVE, 0);
        assert_eq!(s1 & FSMSTAT1_TX_ACTIVE, 0);
        rf.write_u32(RFST, u32::from(ISRFOFF)).unwrap();
        assert_eq!(state(&rf), FSM_IDLE);
        assert_eq!(rf.read_u32(RXENABLE).unwrap(), 0);
    }

    #[test]
    fn a_raised_cca_threshold_below_the_noise_reports_busy() {
        let (mut rf, clock) = radio();
        rf.write_u32(CCACTRL0, 0xC0).unwrap(); // raw -64 < -27
        rf.write_u32(RFST, u32::from(ISRXON)).unwrap();
        clock.publish(1_000 * US);
        assert_eq!(rf.read_u32(FSMSTAT1).unwrap() & FSMSTAT1_CCA, 0);
    }

    #[test]
    fn istxon_holds_tx_active_for_turnaround_plus_frame_then_returns_to_rx() {
        let (mut rf, clock) = radio();
        rf.write_u32(RFST, u32::from(ISRXON)).unwrap();
        rf.write_u32(RFST, u32::from(ISFLUSHTX)).unwrap();
        // PHR length 12 (10 payload + 2 FCS), then 10 payload bytes.
        rf.write_u32(RFDATA, 12).unwrap();
        for b in 0..10u32 {
            rf.write_u32(RFDATA, b).unwrap();
        }
        assert_eq!(rf.read_u32(TXFIFOCNT).unwrap(), 11);
        clock.publish(10_000 * US);
        rf.write_u32(RFST, u32::from(ISTXON)).unwrap();
        let t0 = 10_000 * US;
        assert_ne!(rf.read_u32(FSMSTAT1).unwrap() & FSMSTAT1_TX_ACTIVE, 0);
        assert_eq!(state(&rf), FSM_TX_CALIBRATION);
        clock.publish(t0 + 192 * US);
        assert_eq!(state(&rf), FSM_TX);
        // 5 SHR + 11 FIFO + 2 FCS = 18 bytes = 576 µs after the turnaround.
        clock.publish(t0 + (192 + 576) * US - 1);
        assert_ne!(rf.read_u32(FSMSTAT1).unwrap() & FSMSTAT1_TX_ACTIVE, 0);
        clock.publish(t0 + (192 + 576) * US);
        assert_eq!(rf.read_u32(FSMSTAT1).unwrap() & FSMSTAT1_TX_ACTIVE, 0);
        // SET_RXENMASK_ON_TX (reset 1) keeps RX on: back to RX calibration.
        assert_eq!(state(&rf), FSM_RX_CALIBRATION);
        assert_eq!(rf.last_tx_frame().len(), 11);
        assert_eq!(rf.last_tx_frame()[0], 12);
    }

    #[test]
    fn tx_with_an_empty_fifo_underflows() {
        let (mut rf, _) = radio();
        rf.write_u32(RFST, u32::from(ISTXON)).unwrap();
        assert_eq!(state(&rf), FSM_IDLE);
        assert_ne!(rf.read_u32(RFERRF).unwrap() & RFERRF_TXUNDERF, 0);
    }

    #[test]
    fn rxmask_set_and_clear_drive_rxenable() {
        let (mut rf, _) = radio();
        rf.write_u32(RXMASKSET, 0x20).unwrap();
        assert_eq!(rf.read_u32(RXENABLE).unwrap(), 0x20);
        assert_eq!(state(&rf), FSM_RX_CALIBRATION);
        rf.write_u32(RXMASKCLR, 0x20).unwrap();
        assert_eq!(state(&rf), FSM_IDLE);
    }

    #[test]
    fn mac_timer_state_follows_run() {
        let (mut rf, _) = radio();
        rf.write_u32(MTCTRL, 0x03).unwrap();
        assert_ne!(rf.read_u32(MTCTRL).unwrap() & MTCTRL_STATE, 0);
        rf.write_u32(MTCTRL, 0x02).unwrap();
        assert_eq!(rf.read_u32(MTCTRL).unwrap() & MTCTRL_STATE, 0);
    }

    #[test]
    fn rfrnd_is_deterministic_and_not_constant() {
        let (a, _) = radio();
        let (b, _) = radio();
        let sa: Vec<u32> = (0..32).map(|_| a.read_u32(RFRND).unwrap()).collect();
        let sb: Vec<u32> = (0..32).map(|_| b.read_u32(RFRND).unwrap()).collect();
        assert_eq!(sa, sb);
        assert!(sa.iter().any(|&v| v != sa[0]));
        assert!(sa.iter().all(|&v| v <= 0b11));
    }

    /// Two radios on one air with Contiki-NG's settings: PAN 0xABCD,
    /// extended address `id`, AUTOCRC + AUTOACK, FIFOP unmasked, RX on.
    fn on_air(air: &Ieee802154AirBus, clock: &CycleClock, id: u8) -> Cc2538RfCore {
        let mut rf = Cc2538RfCore::new(DEFAULT_CLOCK_HZ);
        rf.attach_cycle_clock(clock.clone());
        rf.attach_ieee802154_air(air.clone());
        rf.write_u32(FRMCTRL0, FRMCTRL0_AUTOCRC | FRMCTRL0_AUTOACK)
            .unwrap();
        rf.write_u32(PAN_ID0, 0xCD).unwrap();
        rf.write_u32(PAN_ID1, 0xAB).unwrap();
        rf.write_u32(EXT_ADDR0, u32::from(id)).unwrap();
        rf.write_u32(RFIRQM0, RFIRQF0_FIFOP).unwrap();
        rf.write_u32(RFST, u32::from(ISRXON)).unwrap();
        rf
    }

    /// Data frame to `dst` from `src` (extended, PAN-ID compressed), AR set.
    fn send(rf: &mut Cc2538RfCore, dst: u8, src: u8, seq: u8, payload: &[u8]) {
        let fcf: u16 = 0x0001 | (1 << 5) | (1 << 6) | (3 << 10) | (1 << 12) | (3 << 14);
        let mut mhr = fcf.to_le_bytes().to_vec();
        mhr.push(seq);
        mhr.extend_from_slice(&0xABCDu16.to_le_bytes());
        mhr.extend_from_slice(&[dst, 0, 0, 0, 0, 0, 0, 0]);
        mhr.extend_from_slice(&[src, 0, 0, 0, 0, 0, 0, 0]);
        mhr.extend_from_slice(payload);
        rf.write_u32(RFST, u32::from(ISFLUSHTX)).unwrap();
        rf.write_u32(RFDATA, mhr.len() as u32 + 2).unwrap();
        for b in mhr {
            rf.write_u32(RFDATA, u32::from(b)).unwrap();
        }
        rf.write_u32(RFST, u32::from(ISTXON)).unwrap();
    }

    fn tick(rf: &mut Cc2538RfCore) {
        let mut bus = crate::bus::SystemBus::new();
        rf.tick_with_bus(&mut bus);
    }

    #[test]
    fn tx_abort_strobes_cancel_pending_frame_and_ack_at_each_phase() {
        for strobe in [ISRXON, ISRFOFF] {
            for offset_us in [100, 192 + 200] {
                let air = Ieee802154AirBus::new();
                let clock = CycleClock::default();
                let mut a = on_air(&air, &clock, 1);
                let mut b = on_air(&air, &clock, 2);
                clock.publish(1_000 * US);
                send(&mut a, 2, 1, 0x5A, b"hi");
                let end = a.tx.unwrap().end;
                clock.publish((1_000 + offset_us) * US);
                a.write_u32(RFST, u32::from(strobe)).unwrap();
                clock.publish(end + (192 + 500) * US);
                tick(&mut a);
                tick(&mut b);
                assert_eq!(b.read_u32(RXFIFOCNT).unwrap(), 0);
                assert_eq!(a.read_u32(RXFIFOCNT).unwrap(), 0);
                assert!(air.trace_snapshot().is_empty());
                assert_eq!(air.late_publications(), 0);
            }
        }
    }

    #[test]
    fn a_unicast_frame_reaches_the_addressee_fifo_and_is_auto_acked() {
        let air = Ieee802154AirBus::new();
        let clock = CycleClock::default();
        let mut a = on_air(&air, &clock, 1);
        let mut b = on_air(&air, &clock, 2);
        let mut c = on_air(&air, &clock, 3);
        assert!(b.needs_bus_tick() && b.idle_poll_bus_tick());
        clock.publish(1_000 * US);
        send(&mut a, 2, 1, 0x5A, b"hi");
        // MHR = FCF 2 + seq 1 + PAN 2 + dst 8 + src 8 = 21; MPDU = 21 + 2 + FCS 2.
        let first_bit = 1_000 + 192;
        let end = first_bit + (6 + 25) * 32;
        clock.publish((first_bit + 5 * 32) * US);
        assert_ne!(
            b.read_u32(FSMSTAT1).unwrap() & FSMSTAT1_SFD,
            0,
            "SFD while the frame is on the air"
        );
        assert_eq!(b.read_u32(FSMSTAT1).unwrap() & FSMSTAT1_CCA, 0, "busy");
        clock.publish(end * US - 1);
        tick(&mut b);
        assert_eq!(b.read_u32(RXFIFOCNT).unwrap(), 0, "not before the last bit");
        clock.publish(end * US);
        tick(&mut b);
        tick(&mut c);
        assert_eq!(c.read_u32(RXFIFOCNT).unwrap(), 0, "filtered: not for c");
        // Length byte (MPDU incl. FCS), 23 body bytes, RSSI, CRC_OK|corr.
        assert_eq!(b.read_u32(RXFIFOCNT).unwrap(), 1 + 23 + 2);
        let s1 = b.read_u32(FSMSTAT1).unwrap();
        assert_ne!(s1 & FSMSTAT1_FIFOP, 0);
        assert_ne!(s1 & FSMSTAT1_FIFO, 0);
        assert_eq!(b.irq_line_level(), Some(true), "FIFOP unmasked");
        let frame: Vec<u8> = (0..26).map(|_| b.read_u32(RFDATA).unwrap() as u8).collect();
        assert_eq!(frame[0], 25);
        assert_eq!(frame[3], 0x5A, "sequence number");
        assert_eq!(&frame[22..24], b"hi");
        assert_eq!(frame[24] as i8, (SIGNAL_DBM + RSSI_OFFSET_DB) as i8);
        assert_eq!(frame[25], 0x80 | RX_CORRELATION, "CRC_OK");
        assert_eq!(b.read_u32(FSMSTAT1).unwrap() & FSMSTAT1_FIFOP, 0);
        b.write_u32(RFIRQF0, 0).unwrap();
        assert_eq!(b.irq_line_level(), Some(false));
        // The ACK from b, 192 µs after the frame, back at a.
        let ack_end = end + 192 + (6 + 5) * 32;
        clock.publish(ack_end * US);
        tick(&mut a);
        assert_eq!(a.read_u32(RXFIFOCNT).unwrap(), 1 + 3 + 2);
        let ack: Vec<u8> = (0..4).map(|_| a.read_u32(RFDATA).unwrap() as u8).collect();
        assert_eq!(ack, vec![5, 0x02, 0x00, 0x5A]);
        // a's own frame never comes back to a.
        a.write_u32(RFST, u32::from(ISFLUSHRX)).unwrap();
        assert_eq!(a.read_u32(RXFIFOCNT).unwrap(), 0);
        assert_ne!(a.read_u32(RFIRQF1).unwrap() & RFIRQF1_TXDONE, 0);
    }

    /// Illustrative RF values only. No CC2538 board or site measurements were used.
    fn set_fixture_phy(air: &Ieee802154AirBus, ids: std::ops::Range<usize>) {
        use crate::peripherals::ieee802154_air::RadioPhy;
        for id in ids {
            air.set_radio_phy(
                id,
                RadioPhy {
                    tx_power_dbm: 0,
                    sensitivity_dbm: -97,
                    cca_threshold_dbm: -85,
                },
            )
            .unwrap();
        }
    }

    #[test]
    fn measured_link_budget_reaches_radio_rssi_register_and_fifo() {
        let air = Ieee802154AirBus::with_link_budget(6.0);
        let clock = CycleClock::default();
        let mut a = on_air(&air, &clock, 1);
        let mut b = on_air(&air, &clock, 2);
        set_fixture_phy(&air, 0..2);
        air.set_path_loss(0, 1, 65).unwrap();
        air.set_path_loss(1, 0, 65).unwrap();
        clock.publish(1_000 * US);
        send(&mut a, 2, 1, 7, b"link");
        let first_bit = 1_000 + TURNAROUND_US;
        let body = 21 + 4;
        // The extra byte is the PHR: SHR_BYTES counts only the preamble/SFD.
        let end = first_bit + (SHR_BYTES + 1 + body + FCS_BYTES) * BYTE_US;
        clock.publish((first_bit + 5 * BYTE_US) * US);
        assert_eq!(
            b.read_u32(RSSI).unwrap() as u8 as i8,
            (-65 + RSSI_OFFSET_DB) as i8
        );
        clock.publish(end * US);
        tick(&mut b);
        assert_eq!(b.read_u32(RXFIFOCNT).unwrap(), 1 + body as u32 + 2);
        let fifo: Vec<u8> = (0..(1 + body + 2))
            .map(|_| b.read_u32(RFDATA).unwrap() as u8)
            .collect();
        assert_eq!(fifo[1 + body as usize] as i8, (-65 + RSSI_OFFSET_DB) as i8);
        assert_ne!(fifo[2 + body as usize] & 0x80, 0, "CRC_OK from actual MPDU");
        // A separate air with too much loss means no RX.
        let air = Ieee802154AirBus::with_link_budget(6.0);
        let clock = CycleClock::default();
        let mut a = on_air(&air, &clock, 1);
        let mut b = on_air(&air, &clock, 2);
        set_fixture_phy(&air, 0..2);
        air.set_path_loss(0, 1, 120).unwrap();
        clock.publish((end + 5_000) * US);
        send(&mut a, 2, 1, 8, b"link");
        clock.publish((end + 10_000) * US);
        tick(&mut b);
        assert_eq!(b.read_u32(RXFIFOCNT).unwrap(), 0);
    }

    #[test]
    fn rssi_encoding_saturates_register_and_fifo_without_clearing_cca() {
        use crate::peripherals::ieee802154_air::RadioPhy;
        for (power, expected) in [
            (-202, -128),
            (-201, -128),
            (54, 127),
            (55, 127),
            (i16::MAX, 127),
        ] {
            let air = Ieee802154AirBus::with_link_budget(6.0);
            let clock = CycleClock::default();
            let mut a = on_air(&air, &clock, 1);
            let mut b = on_air(&air, &clock, 2);
            for (id, tx) in [(0, power), (1, 0)] {
                air.set_radio_phy(
                    id,
                    RadioPhy {
                        tx_power_dbm: tx,
                        sensitivity_dbm: i16::MIN,
                        cca_threshold_dbm: -85,
                    },
                )
                .unwrap();
            }
            air.set_path_loss(0, 1, 0).unwrap();
            clock.publish(1_000 * US);
            send(&mut a, 2, 1, 7, b"link");
            let first_bit = 1_000 + TURNAROUND_US;
            clock.publish((first_bit + 5 * BYTE_US) * US);
            // The register reports at least the model's noise floor.
            let register = b.read_u32(RSSI).unwrap() as u8 as i8;
            assert_eq!(
                register,
                expected.max((NOISE_FLOOR_DBM + RSSI_OFFSET_DB) as i8)
            );
            if power >= 54 {
                assert_eq!(b.read_u32(FSMSTAT1).unwrap() & FSMSTAT1_CCA, 0);
            }
            let body = 21 + 4;
            let end = first_bit + (SHR_BYTES + 1 + body + FCS_BYTES) * BYTE_US;
            clock.publish(end * US);
            tick(&mut b);
            assert_eq!(b.read_u32(RXFIFOCNT).unwrap(), 1 + body as u32 + 2);
            let fifo: Vec<u8> = (0..(1 + body + 2))
                .map(|_| b.read_u32(RFDATA).unwrap() as u8)
                .collect();
            assert_eq!(fifo[1 + body as usize] as i8, expected);
        }
        assert_eq!(encode_rssi(i32::MIN) as i8, i8::MIN);
        assert_eq!(encode_rssi(i32::MAX) as i8, i8::MAX);
    }

    /// RSSI register at `b` while `a` (and `c`, if `pair`) send at 90 dB
    /// path loss: -90 dBm each, below the -85 dBm `RadioPhy` CCA threshold.
    /// Returns (RSSI as signed raw, FSMSTAT1.CCA at reset, CCA at CCA_THR).
    fn weak_carrier(pair: bool, cca_thr_raw: i8) -> (i8, bool, bool) {
        let air = Ieee802154AirBus::with_link_budget(6.0);
        let clock = CycleClock::default();
        let mut a = on_air(&air, &clock, 1);
        let mut b = on_air(&air, &clock, 2);
        let mut c = on_air(&air, &clock, 3);
        set_fixture_phy(&air, 0..3);
        air.set_path_loss(0, 1, 90).unwrap();
        air.set_path_loss(2, 1, 90).unwrap();
        clock.publish(1_000 * US);
        send(&mut a, 2, 1, 7, b"link");
        if pair {
            send(&mut c, 2, 3, 8, b"link");
        }
        clock.publish((1_000 + TURNAROUND_US + 5 * BYTE_US) * US);
        let rssi = b.read_u32(RSSI).unwrap() as u8 as i8;
        let reset_cca = b.read_u32(FSMSTAT1).unwrap() & FSMSTAT1_CCA != 0;
        b.write_u32(CCACTRL0, u32::from(cca_thr_raw as u8)).unwrap();
        (
            rssi,
            reset_cca,
            b.read_u32(FSMSTAT1).unwrap() & FSMSTAT1_CCA != 0,
        )
    }

    #[test]
    fn rssi_reports_energy_below_the_phy_threshold_and_cca_thr_decides() {
        let raw = |dbm: i32| (dbm + RSSI_OFFSET_DB) as i8;
        // -90 dBm reads as -90 dBm, not as the -100 dBm noise floor.
        let (rssi, reset_cca, low_thr_cca) = weak_carrier(false, raw(-93));
        assert_eq!(rssi, raw(-90));
        assert!(reset_cca, "reset CCA_THR -81 dBm: -90 dBm is clear");
        assert!(!low_thr_cca, "firmware CCA_THR -93 dBm: -90 dBm is busy");
        // Negative control: firmware threshold just above the energy.
        assert!(weak_carrier(false, raw(-89)).2);
        // Two concurrent -90 dBm carriers sum to -87 dBm.
        let (rssi, _, cca) = weak_carrier(true, raw(-88));
        assert_eq!(rssi, raw(-87));
        assert!(!cca, "aggregate energy reaches CCA_THR -88 dBm");
    }

    #[test]
    fn sfd_detects_decodable_signal_below_cca_threshold() {
        for (loss, interferer, expect_sfd) in
            [(90, false, true), (98, false, false), (90, true, false)]
        {
            let air = Ieee802154AirBus::with_link_budget(6.0);
            let clock = CycleClock::default();
            let mut a = on_air(&air, &clock, 1);
            let mut b = on_air(&air, &clock, 2);
            let mut c = on_air(&air, &clock, 3);
            set_fixture_phy(&air, 0..3);
            air.set_path_loss(0, 1, loss).unwrap();
            if interferer {
                air.set_path_loss(2, 1, 90).unwrap();
            }
            clock.publish(1_000 * US);
            send(&mut a, 2, 1, 7, b"link");
            if interferer {
                send(&mut c, 2, 3, 8, b"link");
            }
            let first_bit = 1_000 + TURNAROUND_US;
            clock.publish((first_bit + 5 * BYTE_US) * US - 1);
            assert_eq!(b.read_u32(FSMSTAT1).unwrap() & FSMSTAT1_SFD, 0);
            clock.publish((first_bit + 5 * BYTE_US) * US);
            let status = b.read_u32(FSMSTAT1).unwrap();
            assert_eq!(status & FSMSTAT1_SFD != 0, expect_sfd);
            if loss == 90 && !interferer {
                assert_ne!(status & FSMSTAT1_CCA, 0, "CCA remains clear");
            }
            let end = first_bit + (SHR_BYTES + 1 + 25 + FCS_BYTES) * BYTE_US;
            clock.publish(end * US);
            tick(&mut b);
            assert_eq!(b.read_u32(RXFIFOCNT).unwrap() != 0, expect_sfd);
        }
    }

    #[test]
    fn sfd_stays_high_when_payload_interference_corrupts_the_frame() {
        let air = Ieee802154AirBus::with_link_budget(6.0);
        let clock = CycleClock::default();
        let mut a = on_air(&air, &clock, 1);
        let mut b = on_air(&air, &clock, 2);
        let mut c = on_air(&air, &clock, 3);
        set_fixture_phy(&air, 0..3);
        air.set_path_loss(0, 1, 90).unwrap();
        air.set_path_loss(2, 1, 90).unwrap();
        clock.publish(1_000 * US);
        send(&mut a, 2, 1, 7, b"link");
        let first_bit = 1_000 + TURNAROUND_US;
        let interferer_start = first_bit + (SHR_BYTES + 1 + 21) * BYTE_US;
        clock.publish((first_bit + SHR_BYTES * BYTE_US) * US);
        assert_ne!(b.read_u32(FSMSTAT1).unwrap() & FSMSTAT1_SFD, 0);
        clock.publish((interferer_start - TURNAROUND_US) * US);
        send(&mut c, 2, 3, 8, b"link");
        clock.publish(interferer_start * US);
        assert_ne!(b.read_u32(FSMSTAT1).unwrap() & FSMSTAT1_SFD, 0);
        let end = first_bit + (SHR_BYTES + 1 + 25 + FCS_BYTES) * BYTE_US;
        clock.publish((end - 1) * US);
        assert_ne!(b.read_u32(FSMSTAT1).unwrap() & FSMSTAT1_SFD, 0);
        clock.publish(end * US);
        assert_eq!(b.read_u32(FSMSTAT1).unwrap() & FSMSTAT1_SFD, 0);
        tick(&mut b);
        assert_eq!(b.read_u32(RXFIFOCNT).unwrap(), 0);
    }

    #[test]
    fn stronger_frame_with_blocked_sfd_does_not_enter_fifo_or_trigger_ack() {
        let air = Ieee802154AirBus::with_link_budget(6.0);
        let clock = CycleClock::default();
        let mut a = on_air(&air, &clock, 1);
        let mut b = on_air(&air, &clock, 2);
        let mut c = on_air(&air, &clock, 3);
        set_fixture_phy(&air, 0..3);
        air.set_path_loss(0, 1, 90).unwrap();
        air.set_path_loss(2, 1, 80).unwrap();
        clock.publish(1_000 * US);
        send(&mut a, 2, 1, 7, b"link");
        let first_bit = 1_000 + TURNAROUND_US;
        clock.publish((first_bit + 5 * BYTE_US) * US);
        assert_ne!(b.read_u32(FSMSTAT1).unwrap() & FSMSTAT1_SFD, 0);
        clock.publish((first_bit + 5 * BYTE_US + 1) * US);
        send(&mut c, 2, 3, 8, &[42; 40]);
        let second_bit = first_bit + 5 * BYTE_US + 1 + TURNAROUND_US;
        let second_end = second_bit + (SHR_BYTES + 1 + 21 + 40 + FCS_BYTES) * BYTE_US;
        clock.publish((second_end + TURNAROUND_US + 11 * BYTE_US) * US);
        tick(&mut b);
        assert_eq!(b.read_u32(RXFIFOCNT).unwrap(), 0);
        assert!(!air.trace_snapshot().iter().any(|frame| frame.source == 1));
    }

    #[test]
    fn rx_off_keeps_frames_that_ended_while_rx_was_on() {
        for strobe in [true, false] {
            let air = Ieee802154AirBus::new();
            let clock = CycleClock::default();
            let mut a = on_air(&air, &clock, 1);
            let mut b = on_air(&air, &clock, 2);
            clock.publish(1_000 * US);
            send(&mut a, 2, 1, 7, b"link");
            let end = 1_000 + TURNAROUND_US + (SHR_BYTES + 1 + 25 + FCS_BYTES) * BYTE_US;
            clock.publish(end * US);
            // No bus tick between the last bit and RX off.
            if strobe {
                b.write_u32(RFST, u32::from(ISRFOFF)).unwrap();
            } else {
                b.write_u32(RXMASKCLR, 0x80).unwrap();
            }
            assert_eq!(b.read_u32(RXENABLE).unwrap(), 0);
            assert_eq!(b.read_u32(RXFIFOCNT).unwrap(), 1 + 25 + 2);
        }
    }

    #[test]
    fn link_budget_without_radio_parameters_hears_nothing() {
        // Negative control: enabling the link budget never invents a link.
        let air = Ieee802154AirBus::with_link_budget(6.0);
        let clock = CycleClock::default();
        let mut a = on_air(&air, &clock, 1);
        let mut b = on_air(&air, &clock, 2);
        clock.publish(1_000 * US);
        send(&mut a, 2, 1, 7, b"link");
        let first_bit = 1_000 + TURNAROUND_US;
        clock.publish((first_bit + 5 * BYTE_US) * US);
        assert_eq!(
            b.read_u32(RSSI).unwrap() as u8 as i8,
            (NOISE_FLOOR_DBM + RSSI_OFFSET_DB) as i8,
            "no modelled energy at an unconfigured radio"
        );
        clock.publish(10_000 * US);
        tick(&mut b);
        tick(&mut a);
        assert_eq!(b.read_u32(RXFIFOCNT).unwrap(), 0);
        assert_eq!(a.read_u32(RXFIFOCNT).unwrap(), 0, "no ACK");
        assert_eq!(air.link_drops(), 1, "b dropped a's frame once");
    }

    #[test]
    fn collided_transmitters_do_not_raise_receiver_fifo_or_ack() {
        let air = Ieee802154AirBus::with_link_budget(6.0);
        let clock = CycleClock::default();
        let mut a = on_air(&air, &clock, 1);
        let mut b = on_air(&air, &clock, 2);
        let mut c = on_air(&air, &clock, 3);
        set_fixture_phy(&air, 0..3);
        for (src, dst) in [(0, 1), (2, 1), (1, 0), (1, 2)] {
            air.set_path_loss(src, dst, 60).unwrap();
        }
        clock.publish(1_000 * US);
        send(&mut a, 2, 1, 1, b"same");
        send(&mut c, 2, 3, 2, b"same");
        clock.publish(10_000 * US);
        tick(&mut b);
        tick(&mut a);
        tick(&mut c);
        assert_eq!(b.read_u32(RXFIFOCNT).unwrap(), 0, "equal-power collision");
        assert_eq!(a.read_u32(RXFIFOCNT).unwrap(), 0, "no phantom ACK for a");
        assert_eq!(c.read_u32(RXFIFOCNT).unwrap(), 0, "no phantom ACK for c");
    }

    #[test]
    fn ideal_air_still_delivers_overlapping_frames() {
        // Negative control for the collision test: same timing, default air.
        // Ideal air has no capture and no link budget, but one radio still
        // acquires one SFD: both delimiters start at the same instant, so the
        // air keeps the first in source order (a) and the radio queues that
        // frame. The link-budget collision test queues none.
        let air = Ieee802154AirBus::new();
        let clock = CycleClock::default();
        let mut a = on_air(&air, &clock, 1);
        let mut b = on_air(&air, &clock, 2);
        let mut c = on_air(&air, &clock, 3);
        clock.publish(1_000 * US);
        send(&mut a, 2, 1, 1, b"same");
        send(&mut c, 2, 3, 2, b"same");
        clock.publish(10_000 * US);
        tick(&mut b);
        assert_eq!(b.read_u32(RXFIFOCNT).unwrap(), 1 + 25 + 2);
        // The queued frame is a's: its DSN is 1, not c's 2.
        assert_eq!(b.read_u32(RFDATA).unwrap(), 25 + 2);
        assert_eq!(b.read_u32(RFDATA).unwrap(), 0x0061);
        assert_eq!(b.read_u32(RFDATA).unwrap(), 0x00DC);
        assert_eq!(b.read_u32(RFDATA).unwrap(), 1);
        assert_eq!(air.link_drops(), 0);
    }

    /// a sends at 1,000 µs (first bit 1,192 µs). b, whose clock is
    /// `b_lag_us` behind a's, toggles RX with `strobe` at `b_at_us` on its
    /// own clock, after a's frame was published. Returns (b's RX FIFO
    /// bytes, a's RX FIFO bytes = the ACK, ACKs on the air).
    fn rx_switch_before_first_bit(b_on: bool, b_lag_us: u64, b_at_us: u64) -> (u32, u32, usize) {
        let air = Ieee802154AirBus::new();
        let (clock_a, clock_b) = (CycleClock::default(), CycleClock::default());
        let mut a = on_air(&air, &clock_a, 1);
        let mut b = on_air(&air, &clock_b, 2);
        if b_on {
            b.write_u32(RFST, u32::from(ISRFOFF)).unwrap();
        }
        clock_a.publish(1_000 * US);
        clock_b.publish((1_000 - b_lag_us) * US);
        send(&mut a, 2, 1, 0x33, b"hi");
        clock_b.publish(b_at_us * US);
        let strobe = if b_on { ISRXON } else { ISRFOFF };
        b.write_u32(RFST, u32::from(strobe)).unwrap();
        let end = 1_000 + TURNAROUND_US + (SHR_BYTES + 1 + 25) * BYTE_US;
        let ack_end = end + TURNAROUND_US + (6 + 5) * BYTE_US;
        clock_b.publish(end * US);
        tick(&mut b);
        clock_a.publish(ack_end * US);
        tick(&mut a);
        let acks = air
            .trace_snapshot()
            .iter()
            .filter(|f| f.mpdu.len() == 5)
            .count();
        (
            b.read_u32(RXFIFOCNT).unwrap(),
            a.read_u32(RXFIFOCNT).unwrap(),
            acks,
        )
    }

    #[test]
    fn autoack_follows_rx_switching_between_tx_strobe_and_first_bit() {
        let frame = 1 + 23 + 2;
        let ack = 1 + 3 + 2;
        // b turns RX off 100 µs after a's strobe: no frame, no false ACK.
        assert_eq!(rx_switch_before_first_bit(false, 0, 1_100), (0, 0, 0));
        // b's clock is 100 µs behind; it turns RX on at 950 µs, calibrated
        // at 1,142 µs before the first bit: it receives and ACKs.
        assert_eq!(rx_switch_before_first_bit(true, 100, 950), (frame, ack, 1));
        // Negative control: RX on at 1,050 µs is calibrated after the first
        // bit: neither the frame nor an ACK.
        assert_eq!(rx_switch_before_first_bit(true, 100, 1_050), (0, 0, 0));
    }

    /// a sends on channel 0x0B at 1,000 µs (first bit 1,192 µs). b starts
    /// on `start` and writes each `(µs after the first bit, FREQCTRL)` hop.
    /// b drains its FIFO only after the frame and the ACK slot. Returns (b's
    /// RX FIFO bytes, a's RX FIFO bytes = the ACK).
    fn channel_hops(start: u32, hops: &[(u64, u32)]) -> (u32, u32) {
        let air = Ieee802154AirBus::new();
        let clock = CycleClock::default();
        let mut a = on_air(&air, &clock, 1);
        let mut b = on_air(&air, &clock, 2);
        b.write_u32(FREQCTRL, start).unwrap();
        clock.publish(1_000 * US);
        send(&mut a, 2, 1, 0x44, b"hi");
        let first_bit = 1_000 + TURNAROUND_US;
        for &(after, freq) in hops {
            clock.publish((first_bit + after) * US);
            b.write_u32(FREQCTRL, freq).unwrap();
        }
        let end = first_bit + (SHR_BYTES + 1 + 25) * BYTE_US;
        let ack_end = end + TURNAROUND_US + (6 + 5) * BYTE_US;
        clock.publish((ack_end + 1_000) * US);
        tick(&mut b);
        tick(&mut a);
        (
            b.read_u32(RXFIFOCNT).unwrap(),
            a.read_u32(RXFIFOCNT).unwrap(),
        )
    }

    #[test]
    fn fifo_delivery_follows_the_channel_over_the_whole_frame() {
        let (frame, ack) = (1 + 23 + 2, 1 + 3 + 2);
        let (on, off) = (0x0B, 0x0C);
        assert_eq!(channel_hops(on, &[]), (frame, ack), "control");
        // Into the frame's channel halfway: the first bit was missed.
        assert_eq!(channel_hops(off, &[(400, on)]), (0, 0));
        // Out of it halfway, then drained on the other channel.
        assert_eq!(channel_hops(on, &[(400, off)]), (0, 0));
        // Away and back onto it within the frame.
        assert_eq!(channel_hops(on, &[(300, off), (500, on)]), (0, 0));
        // A change after the last bit keeps the received frame in the FIFO.
        assert_eq!(channel_hops(on, &[(1_200, off)]), (frame, ack));
    }

    #[test]
    fn a_receiver_that_is_off_or_on_another_channel_hears_nothing() {
        let air = Ieee802154AirBus::new();
        let clock = CycleClock::default();
        let mut a = on_air(&air, &clock, 1);
        let mut b = on_air(&air, &clock, 2);
        let mut c = on_air(&air, &clock, 3);
        b.write_u32(RFST, u32::from(ISRFOFF)).unwrap();
        assert!(!b.needs_bus_tick() && !b.idle_poll_bus_tick());
        c.write_u32(FREQCTRL, 0x0B + 5).unwrap();
        clock.publish(1_000 * US);
        send(&mut a, 2, 1, 1, b"x");
        send(&mut a, 3, 1, 2, b"x");
        clock.publish(100_000 * US);
        tick(&mut b);
        tick(&mut c);
        assert_eq!(b.read_u32(RXFIFOCNT).unwrap(), 0);
        assert_eq!(c.read_u32(RXFIFOCNT).unwrap(), 0);
        // No ACK either: nobody was listening on the channel.
        tick(&mut a);
        assert_eq!(a.read_u32(RXFIFOCNT).unwrap(), 0);
    }

    #[test]
    fn without_an_air_no_irq_line_is_driven() {
        let (rf, _) = radio();
        assert_eq!(rf.irq_line_level(), None);
        assert!(!rf.needs_bus_tick());
    }

    #[test]
    fn without_a_clock_transitions_are_immediate() {
        let mut rf = Cc2538RfCore::new(DEFAULT_CLOCK_HZ);
        rf.write_u32(RFST, u32::from(ISRXON)).unwrap();
        assert_eq!(state(&rf), FSM_SFD_WAIT);
        assert_eq!(rf.read_u32(RSSISTAT).unwrap(), 1);
    }
}
