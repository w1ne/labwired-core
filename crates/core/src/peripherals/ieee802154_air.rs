// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

//! Shared IEEE 802.15.4 (2.4-GHz O-QPSK, 250 kbit/s) air: the medium the
//! radios of one world exchange frames over.
//!
//! The same pattern as [`crate::peripherals::ble_air::BleAirBus`]: a shared
//! `Arc<Mutex<…>>` registry, isolated per bus, with a bounded TX trace. What
//! travels is the MPDU exactly as the transmitting radio built it (MHR,
//! payload and the 2-byte FCS), stamped with the world time of its first
//! and last bit.
//!
//! ## Faithfully modelled
//!
//! * **The frame.** [`AirFrame::mpdu`] is the transmitter's TX FIFO payload
//!   plus the FCS (CRC-16/KERMIT, IEEE 802.15.4-2006 §7.2.1.9) appended by
//!   the transmitter's AUTOCRC hardware.
//! * **Timing.** 32 µs per byte: SHR (4-byte preamble + SFD) + PHR + MPDU
//!   ([`airtime_ns`]). A receiver sees a frame only once the receiver's own
//!   time has passed the frame's last bit, and only if it was listening when
//!   the frame's first bit went out.
//! * **Broadcast.** Every registered radio on the channel sees every frame
//!   (per-receiver delivery mask), as on a real shared channel.
//! * **Hardware acknowledgments.** The CC2538 AUTOACK hardware decides from
//!   its own frame-filter settings alone (SWRU319C §23.9.8.3), so the air
//!   makes that decision for every registered receiver and queues the
//!   5-byte ACK from that receiver 12 symbols (192 µs) after the frame ends
//!   (IEEE 802.15.4-2006 §7.5.6.4.2 aTurnaroundTime). Receivers publish
//!   time-stamped [`RxFilter`] settings ([`Ieee802154AirBus::set_filter_at`]);
//!   a receiver ACKs only if it listened on the channel with AUTOACK
//!   accepting the frame from the first bit to the last bit, and decoded it.
//!   The air decides when it is first queried at or after the ACK start, in
//!   ACK start order, so an ACK's energy counts in later decisions and an
//!   ACK that is never sent masks nothing. Under conservative stepping (a
//!   round shorter than 192 µs) every radio has passed the frame's last bit
//!   by then, so the decision does not depend on the query order.
//! * **Frame filtering** ([`filter`]): SWRU319C §23.9.5.1, length, reserved
//!   FCF bits, frame version, address modes, destination PAN/short/extended
//!   address and the per-frame-type rules.
//!
//! ## Idealised
//!
//! * Lossless and collision-free by default: no path loss, range, dynamic
//!   interference or capture. [`Ieee802154AirBus::with_link_budget`] opts in
//!   to a packet-level link budget instead (see [`RadioPhy`]): caller-supplied
//!   TX power, sensitivity, CCA threshold, directed per-pair or per-group path
//!   loss and a capture margin. One shared bus with group path loss models
//!   interference between cells; channels stay orthogonal (no adjacent-channel
//!   leakage). Capture and CCA sum only the energy that is on the air at
//!   the same instant. [`Ieee802154AirBus::cca_busy`] and [`CsmaCa`] give
//!   transmitting MACs the unslotted CSMA-CA inputs. Optional predeclared channel blackout windows
//!   deterministically suppress overlapping frames and their automatic ACKs.
//!   Outside those windows, the raw decode path accepts overlapping transmissions;
//!   a receiver still needs to acquire the frame's SFD. Every node hears
//!   every other node (the Renode `cc2538_rpl-udp` topology puts the two
//!   clients out of each other's range; here they hear each other too).
//! * RF configuration is untimed and becomes immutable after the first
//!   transmission. Reapplying an identical setting is allowed. Configure all
//!   radios and links before publishing frames; later registrations remain
//!   disconnected in link-budget mode.
//! * Untimed [`Ieee802154AirBus::set_filter`] settings apply to every ACK
//!   not decided yet. A frame pushed, or a timed setting
//!   ([`Ieee802154AirBus::set_filter_at`]) published, after ACKs that it can
//!   change were decided (not conservative stepping) makes the air decide
//!   those ACKs again in order (withdraw, create, or rewrite the
//!   frame-pending bit). A revision that an ACK already consumed, or a radio
//!   that already observed the air past the ACK start, cannot follow is
//!   counted as a late publication. The acknowledging radio's own FSM does
//!   not show the ACK transmission.
//! * An aborted firmware transmission leaves its emitted prefix as energy
//!   and possible SFD acquisition, but cannot be delivered or ACKed. The
//!   bounded trace records complete frames only. If a prior observation or
//!   forgotten history cannot be revised, the abort is reported as late.
//! * Link-budget energy of consumed frames is reclaimed behind the newest
//!   transmission. A later transmission that starts before the end of
//!   reclaimed energy that the watermark did not settle, or that overlaps
//!   a frame some receiver already decided on, is counted as a late
//!   publication: the earlier decision is kept, not revised.
//! * A transmission that overlaps a carrier, SFD, RSSI or CCA window another
//!   radio able to hear it already observed, an observer's own transmission
//!   over a link-budget SFD window, and a timed receive setting that changes
//!   listening or channel during an SFD window or the settings over a frame
//!   already consumed with [`Ieee802154AirBus::take_received_heard`], are
//!   counted the same way. An earlier result cannot be withdrawn from its
//!   caller, even if a later query produces a different result.
//! * Revision state and timed receive history are kept until the caller
//!   declares progress ([`Ieee802154AirBus::set_progress_watermark`]); the
//!   air never infers it from query or transmission times. Without a
//!   watermark both are bounded by depth, and a late transmission or
//!   setting that the retained state cannot honour is counted
//!   ([`Ieee802154AirBus::late_publications`],
//!   [`Ieee802154AirBus::history_evictions`]), never silently assumed.
//! * `MODIFY_FT_FILTER`, source matching and AUTOPEND are not modelled; the
//!   ACK frame-pending bit is `FRMCTRL1.PENDING_OR` only.
//! * SFD reflects acquisition and remains asserted until the frame ends or
//!   reception stops. Delimiters arriving during an existing acquisition
//!   cannot replace it. Overlap chains are retained in the bounded frame queue;
//!   a publication overlapping reclaimed history is counted as late. Early
//!   SFD deassertion on address rejection is not modelled; frame filtering is
//!   applied to completed frames.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex};

/// One byte on the air: 2 symbols of 16 µs.
pub const BYTE_NS: u64 = 32_000;
/// SHR (4-byte preamble + 1-byte SFD) plus the 1-byte PHR.
pub const SHR_PHR_BYTES: u64 = 6;
/// SFD fully received: preamble + SFD.
pub const SFD_NS: u64 = 5 * BYTE_NS;
/// aTurnaroundTime, 12 symbols: TX after an RX ends (the ACK delay).
pub const TURNAROUND_NS: u64 = 192_000;
/// Frames kept on the air before the oldest is dropped.
const AIR_DEPTH: usize = 256;
/// Frames kept in the inspection trace.
const TX_HISTORY_CAP: usize = 200;
/// Bound the scenario input independently of the endpoint count.
const MAX_INTERFERENCE_WINDOWS: usize = 4096;
/// Longest PPDU (127-byte MPDU). Link-budget mode keeps consumed frames this
/// long behind the newest transmission start so they still count as energy.
const MAX_PPDU_NS: u64 = (SHR_PHR_BYTES + 127) * BYTE_NS;
/// Timed receive settings kept per radio before the oldest is dropped and
/// counted in [`Ieee802154AirBus::history_evictions`].
const MAX_RX_HISTORY: usize = AIR_DEPTH;
/// Carrier, SFD, RSSI and CCA observations kept before the oldest is dropped; a
/// later transmission that overlaps the span of the dropped ones is counted
/// in [`Ieee802154AirBus::late_publications`].
const MAX_OBSERVATIONS: usize = AIR_DEPTH;
/// Bounded registration capacity; permits a 60,000-node logical fleet plus routers.
/// This is an endpoint limit, not a radio-throughput or world-scaling claim.
pub const MAX_NODES: usize = 65_536;

/// On-air duration of an MPDU of `mpdu_len` bytes (FCS included).
pub fn airtime_ns(mpdu_len: usize) -> u64 {
    (SHR_PHR_BYTES + mpdu_len as u64) * BYTE_NS
}

/// IEEE 802.15.4 FCS: CRC-16/KERMIT (ITU-T polynomial, reflected, init 0),
/// transmitted low byte first.
pub fn fcs(data: &[u8]) -> u16 {
    let mut crc: u16 = 0;
    for &b in data {
        crc ^= u16::from(b);
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0x8408
            } else {
                crc >> 1
            };
        }
    }
    crc
}

/// Link-budget parameters for one radio, in dBm. The caller supplies them
/// from a datasheet or a bench calibration; the air never invents an antenna.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RadioPhy {
    pub tx_power_dbm: i16,
    pub sensitivity_dbm: i16,
    /// CCA mode 1 (energy above threshold) for [`Ieee802154AirBus::on_air`].
    pub cca_threshold_dbm: i16,
}

/// Opt-in, receiver-specific link budget. A radio without a [`RadioPhy`] or
/// a directed link without a path loss is disconnected: propagation is never
/// guessed. The capture margin is a calibration input, not an IEEE 802.15.4
/// constant: a frame decodes only if its power exceeds the linear sum of all
/// overlapping same-channel energy at that receiver by this margin.
///
/// Path loss is looked up per directed radio pair first, then per directed
/// pair of caller-defined radio groups (for example one group per cell), so
/// a fleet does not need a quadratic pair table.
#[derive(Debug, Default)]
struct LinkBudget {
    capture_margin_db: f64,
    radios: Vec<Option<RadioPhy>>,
    path_loss_db: HashMap<(usize, usize), i16>,
    loss_windows: HashMap<(usize, usize), (std::ops::Range<u64>, i16)>,
    groups: Vec<Option<u32>>,
    group_path_loss_db: HashMap<(u32, u32), i16>,
}

/// aUnitBackoffPeriod: 20 symbols (IEEE 802.15.4-2006 §7.4.1).
pub const UNIT_BACKOFF_NS: u64 = 320_000;
/// CCA detection time: 8 symbols (IEEE 802.15.4-2006 §6.9.9).
pub const CCA_NS: u64 = 128_000;

/// Unslotted CSMA-CA parameters (IEEE 802.15.4-2006 §7.5.1.4, Figure 69).
/// The algorithm belongs to the transmitting MAC; this type only fixes the
/// backoff arithmetic so every caller uses the same rules. The caller owns
/// the random source and must make it deterministic for replay.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CsmaCa {
    /// macMinBE.
    pub min_be: u8,
    /// macMaxBE.
    pub max_be: u8,
    /// macMaxCSMABackoffs.
    pub max_backoffs: u8,
}

impl Default for CsmaCa {
    /// The IEEE 802.15.4-2006 Table 86 PIB defaults: 3, 5 and 4.
    fn default() -> Self {
        Self {
            min_be: 3,
            max_be: 5,
            max_backoffs: 4,
        }
    }
}

impl CsmaCa {
    /// The standard's attribute ranges: macMinBE 0..=macMaxBE,
    /// macMaxBE 3..=8, macMaxCSMABackoffs 0..=5.
    pub fn validate(&self) -> Result<(), &'static str> {
        if !(3..=8).contains(&self.max_be) || self.min_be > self.max_be || self.max_backoffs > 5 {
            return Err("CSMA-CA parameters outside IEEE 802.15.4 ranges");
        }
        Ok(())
    }

    /// Random backoff before CCA number `nb` (0-based): `random mod 2^BE`
    /// unit periods, with BE = min(macMinBE + nb, macMaxBE).
    pub fn backoff_ns(&self, nb: u8, random: u64) -> u64 {
        let be = self.min_be.saturating_add(nb).min(self.max_be);
        (random & ((1u64 << be) - 1)) * UNIT_BACKOFF_NS
    }
}

/// A receiver's frame-filter and AUTOACK settings (FRMFILT0/1, FRMCTRL0/1,
/// the FFSM local address), plus whether it is listening and on which
/// channel.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RxFilter {
    pub listening: bool,
    /// Channel key: the radio's frequency setting (CC2538 `FREQCTRL`).
    pub channel: u32,
    /// FRMFILT0: FRM_FILTER_EN, PAN_COORDINATOR, MAX_FRAME_VERSION,
    /// FCF_RESERVED_MASK.
    pub frame_filter: bool,
    pub pan_coordinator: bool,
    pub max_frame_version: u8,
    pub fcf_reserved_mask: u8,
    /// FRMFILT1 ACCEPT_FT_0..3 (bit 0 = beacon) and ACCEPT_FT_4TO7 (bit 4).
    pub accept_types: u8,
    pub autoack: bool,
    /// FRMCTRL1.PENDING_OR: every ACK carries frame-pending.
    pub ack_pending: bool,
    pub pan_id: u16,
    pub short_addr: u16,
    /// Extended address as the over-the-air (little-endian) byte order.
    pub ext_addr: [u8; 8],
}

/// Outcome of [`filter`] for one MPDU.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FilterVerdict {
    pub accepted: bool,
    /// AUTOACK would acknowledge it (§23.9.8.3).
    pub ack: bool,
}

/// SWRU319C §23.9.5.1 frame filtering for `mpdu` (FCS included), and the
/// §23.9.8.3 AUTOACK decision.
pub fn filter(f: &RxFilter, mpdu: &[u8]) -> FilterVerdict {
    let reject = FilterVerdict {
        accepted: false,
        ack: false,
    };
    let len = mpdu.len();
    let crc_ok = len >= 2 && {
        let (body, tail) = mpdu.split_at(len - 2);
        fcs(body) == u16::from_le_bytes([tail[0], tail[1]])
    };
    if !f.frame_filter {
        return FilterVerdict {
            accepted: true,
            ack: false,
        };
    }
    if !(5..=127).contains(&len) {
        return reject;
    }
    let fcf = u16::from_le_bytes([mpdu[0], mpdu[1]]);
    let ftype = (fcf & 0x7) as u8;
    let ack_request = fcf & (1 << 5) != 0;
    let pan_comp = fcf & (1 << 6) != 0;
    let reserved = ((fcf >> 7) & 0x7) as u8;
    let dst_mode = (fcf >> 10) & 0x3;
    let version = ((fcf >> 12) & 0x3) as u8;
    let src_mode = (fcf >> 14) & 0x3;
    if reserved & f.fcf_reserved_mask != 0 || version > f.max_frame_version {
        return reject;
    }
    if dst_mode == 1 || src_mode == 1 {
        return reject;
    }
    let addr_len = |mode: u16| match mode {
        2 => 2,
        3 => 8,
        _ => 0,
    };
    let dst_pan_len = if dst_mode != 0 { 2 } else { 0 };
    let src_pan_len = if src_mode != 0 && !(pan_comp && dst_mode != 0) {
        2
    } else {
        0
    };
    let min_len = 3 + dst_pan_len + addr_len(dst_mode) + src_pan_len + addr_len(src_mode) + 2;
    if len < min_len {
        return reject;
    }
    let mut p = 3;
    let mut broadcast_destination = false;
    if dst_mode != 0 {
        let pan = u16::from_le_bytes([mpdu[p], mpdu[p + 1]]);
        p += 2;
        if pan != f.pan_id && pan != 0xFFFF {
            return reject;
        }
        if dst_mode == 2 {
            let a = u16::from_le_bytes([mpdu[p], mpdu[p + 1]]);
            broadcast_destination = a == 0xFFFF;
            p += 2;
            if a != f.short_addr && a != 0xFFFF {
                return reject;
            }
        } else {
            if mpdu[p..p + 8] != f.ext_addr {
                return reject;
            }
            p += 8;
        }
    }
    let src_pan = if src_pan_len == 2 {
        Some(u16::from_le_bytes([mpdu[p], mpdu[p + 1]]))
    } else {
        None
    };
    let accepts = |bit: u8| f.accept_types & (1 << bit) != 0;
    let ok = match ftype {
        0 => {
            accepts(0)
                && len >= 9
                && dst_mode == 0
                && src_mode >= 2
                && (src_pan == Some(f.pan_id) || f.pan_id == 0xFFFF)
        }
        1 | 3 => {
            accepts(if ftype == 1 { 1 } else { 3 })
                && len >= 9
                && (dst_mode != 0
                    || (src_mode != 0 && f.pan_coordinator && src_pan == Some(f.pan_id)))
        }
        2 => accepts(2) && len == 5,
        _ => accepts(4) && len >= 9,
    };
    FilterVerdict {
        accepted: ok,
        ack: ok
            && f.autoack
            && ack_request
            && !broadcast_destination
            && ftype != 0
            && ftype != 2
            && crc_ok,
    }
}

/// One frame on the air.
#[derive(Debug, Clone, serde::Serialize)]
pub struct AirFrame {
    /// Monotonic within the air.
    pub seq: u64,
    /// Transmitting radio (its [`Ieee802154AirBus::register`] index).
    pub source: usize,
    pub channel: u32,
    /// MHR + payload + FCS.
    pub mpdu: Vec<u8>,
    /// First bit (preamble) and last bit, in world ns.
    pub start_ns: u64,
    pub end_ns: u64,
    /// A declared channel blackout overlapped this frame. It was never delivered.
    pub dropped_by_interference: bool,
}

/// Delivery state belongs only to pending frames, not serialized trace copies.
/// The growable bitset preserves late registration and out-of-order end times.
#[derive(Debug)]
struct PendingFrame {
    frame: AirFrame,
    seen: Vec<u64>,
    seen_count: usize,
    // Opt-in behavioral mode: endpoint IDs eligible when this frame was pushed.
    audience: Option<Vec<usize>>,
    // Link-budget mode: the data frame a generated ACK answers, and whether a
    // later overlapping transmission withdrew that ACK.
    ack_parent: Option<u64>,
    cancelled: bool,
    // A truncated transmission still contributes its emitted energy, but
    // cannot be delivered as a complete frame.
    incomplete: bool,
    // A receiver other than the source made its decode decision on this
    // frame: a later overlapping transmission cannot change that decision.
    decided: bool,
}

impl PendingFrame {
    fn new(frame: AirFrame, nodes: usize, audience: Option<Vec<usize>>) -> Self {
        let slots = audience.as_ref().map_or(nodes, Vec::len);
        let mut pending = Self {
            frame,
            seen: vec![0; slots.div_ceil(64)],
            seen_count: 0,
            audience,
            ack_parent: None,
            cancelled: false,
            incomplete: false,
            decided: false,
        };
        if pending.audience.is_none() {
            pending.mark_seen(pending.frame.source);
        }
        pending
    }

    fn fully_seen(&self, nodes: usize) -> bool {
        self.seen_count >= self.audience.as_ref().map_or(nodes, Vec::len)
    }

    fn slot(&self, node: usize) -> Option<usize> {
        match &self.audience {
            Some(audience) => audience.binary_search(&node).ok(),
            None => Some(node),
        }
    }

    fn unseen_by(&self, node: usize) -> bool {
        self.slot(node).is_some_and(|slot| {
            self.seen
                .get(slot / 64)
                .is_none_or(|word| word & (1u64 << (slot % 64)) == 0)
        })
    }

    /// Legacy mode permits late registrations; snapshot mode requires membership.
    fn mark_seen(&mut self, node: usize) -> bool {
        let Some(slot) = self.slot(node) else {
            return false;
        };
        let word = slot / 64;
        let bit = 1u64 << (slot % 64);
        if word >= self.seen.len() {
            self.seen.resize(word + 1, 0);
        }
        if self.seen[word] & bit != 0 {
            return false;
        }
        self.seen[word] |= bit;
        self.seen_count += 1;
        true
    }
}

/// A data frame that requested an acknowledgment. Its ACKs are decided in
/// ACK start order, once the air is queried at or after the ACK start.
#[derive(Debug)]
struct AckRequest {
    frame: AirFrame,
    /// Snapshot mode: the channel's listeners when the data frame was pushed.
    /// Those still listening when an ACK is pushed are its audience.
    listeners: Option<Vec<usize>>,
    /// Every ACK pushed for this frame, so that a revision finds it even
    /// after the air reclaimed it.
    acks: Vec<SentAck>,
}

/// An ACK pushed for a data frame, as last decided.
#[derive(Debug, Clone, Copy)]
struct SentAck {
    source: usize,
    seq: u64,
    withdrawn: bool,
    /// The frame-pending bit the ACK carries.
    pending: bool,
}

/// The 5-byte hardware ACK for the data frame with sequence number `dsn`.
fn ack_mpdu(dsn: u8, pending: bool) -> Vec<u8> {
    let mut mpdu = vec![0x02, 0x00, dsn];
    if pending {
        mpdu[0] |= 1 << 4;
    }
    let c = fcs(&mpdu);
    mpdu.extend_from_slice(&c.to_le_bytes());
    mpdu
}

/// `(ACK start, data seq)`: the order in which ACK decisions are made.
type AckKey = (u64, u64);

/// A carrier, SFD, RSSI or CCA result of radio `node`: decided from the frames
/// of other radios on `channel` over `[from_ns, to_ns)`. A frame published
/// later that overlaps the window could have changed the result.
#[derive(Debug, Clone, Copy)]
struct Observation {
    node: usize,
    channel: u32,
    from_ns: u64,
    to_ns: u64,
    sfd: bool,
}

/// Receive settings older than this can still decide an ACK: a data frame's
/// first bit is at most this far before its ACK start.
const ACK_LOOKBACK_NS: u64 = TURNAROUND_NS + MAX_PPDU_NS;

struct InterferenceObserver(Box<dyn Fn(usize, u32, u64, bool) + Send + Sync>);

impl std::fmt::Debug for InterferenceObserver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("InterferenceObserver(..)")
    }
}

#[derive(Debug, Default)]
struct Air {
    /// Latest published receive settings of each radio, in effect from
    /// `rx_since`. `rx_history` keeps the earlier settings, oldest first,
    /// that a pending ACK decision can still need.
    nodes: Vec<RxFilter>,
    rx_since: Vec<u64>,
    rx_history: Vec<Vec<(u64, RxFilter)>>,
    snapshot_listeners: bool,
    burst_depth: Option<usize>,
    listeners: BTreeMap<u32, BTreeSet<usize>>,
    frames: VecDeque<PendingFrame>,
    // Conservative bounds. Eviction or cancellation can leave them wider
    // than necessary, which only causes an extra scan.
    earliest_end: Option<u64>,
    decided_until: u64,
    // Sorted endpoint IDs preserve the old ACK insertion order. Radios that
    // cannot ACK at any retained time do not participate in this per-channel
    // candidate scan.
    ack_candidates: BTreeMap<u32, BTreeSet<usize>>,
    /// ACK decisions not made yet, and the latest ones made (kept so that a
    /// late out-of-order transmission can revise them).
    unresolved: BTreeMap<AckKey, AckRequest>,
    resolved: BTreeMap<AckKey, AckRequest>,
    /// Every ACK starting at or before this time is decided.
    resolved_ns: u64,
    /// Latest data-frame end among decided ACK requests.
    resolved_max_end: u64,
    /// Caller-declared progress: no later transmission starts, and no later
    /// timed receive setting takes effect, before this time.
    settled_ns: u64,
    /// Latest data-frame end among decided requests no longer retained; a
    /// later transmission that starts earlier cannot revise them.
    forgotten_end_ns: u64,
    /// Latest end of a frame whose energy was reclaimed after the watermark;
    /// a later link-budget transmission that starts earlier is not modelled
    /// against it.
    energy_forgotten_end_ns: u64,
    /// End of a reclaimed frame whose SFD acquisition may have blocked a
    /// subsequently published overlapping frame, including on ideal air.
    sfd_forgotten_end_ns: u64,
    /// Every radio observation (reception, carrier or energy) so far covers
    /// the air before this time. An ACK decision that changes after it was
    /// observable invalidates an earlier observation.
    observed_ns: u64,
    /// Carrier, SFD, RSSI and CCA results not yet settled by the watermark,
    /// oldest first, bounded by [`MAX_OBSERVATIONS`].
    observations: VecDeque<Observation>,
    /// Span `[first start, last end)` of the observations dropped beyond
    /// the depth, if any.
    observations_forgotten: Option<(u64, u64)>,
    /// Span of evicted SFD observations, conservatively shared by all nodes.
    sfd_observations_forgotten: Option<(u64, u64)>,
    /// Per radio: latest end of a frame it consumed with a receive-settings
    /// decision ([`Ieee802154AirBus::take_received_heard`]). That decision
    /// is final: a later timed setting that changes the settings in effect
    /// before this time cannot revise it.
    heard_end_ns: Vec<u64>,
    late_publications: u64,
    history_evictions: u64,
    pending_evictions: u64,
    interference_windows: BTreeMap<u32, Vec<(u64, u64)>>,
    interference_window_count: usize,
    interference_drops: u64,
    interference_observer: Option<InterferenceObserver>,
    next_seq: u64,
    history: VecDeque<AirFrame>,
    phy: Option<LinkBudget>,
    newest_start_ns: u64,
    link_drops: u64,
}

impl Air {
    fn push(
        &mut self,
        source: usize,
        channel: u32,
        mpdu: Vec<u8>,
        start_ns: u64,
        ack_parent: Option<u64>,
        listeners: Option<&[usize]>,
    ) -> AirFrame {
        let end_ns = start_ns.saturating_add(airtime_ns(mpdu.len()));
        // The schedule is immutable after the first transmission. Interference
        // is known even when different native nodes are within a lockstep round.
        let dropped_by_interference =
            self.interference_windows
                .get(&channel)
                .is_some_and(|windows| {
                    let i = windows.partition_point(|&(_, end)| end <= start_ns);
                    windows.get(i).is_some_and(|&(start, _)| start < end_ns)
                });
        if dropped_by_interference {
            self.account_interference(source, channel, start_ns, true);
        }
        let frame = AirFrame {
            seq: self.next_seq,
            source,
            channel,
            end_ns,
            mpdu,
            start_ns,
            dropped_by_interference,
        };
        self.next_seq += 1;
        let audience =
            listeners.map(|ids| ids.iter().copied().filter(|&id| id != source).collect());
        let mut pending = PendingFrame::new(frame.clone(), self.nodes.len(), audience);
        pending.ack_parent = ack_parent;
        self.earliest_end = Some(self.earliest_end.unwrap_or(end_ns).min(end_ns));
        self.frames.push_back(pending);
        self.newest_start_ns = self.newest_start_ns.max(start_ns);
        while self.frames.len() > self.burst_depth.unwrap_or(AIR_DEPTH) {
            if let Some(old) = self.frames.pop_front() {
                // Even a consumed frame may still decide a later SFD in its
                // overlap chain. Dropping it makes that replay incomplete.
                let overlaps = self.frames.iter().any(|p| {
                    !p.cancelled
                        && (p.frame.channel == old.frame.channel || self.phy.is_some())
                        && p.frame.start_ns < old.frame.end_ns
                        && old.frame.start_ns < p.frame.end_ns
                });
                let requested = ack_parent == Some(old.frame.seq)
                    || self
                        .unresolved
                        .values()
                        .chain(self.resolved.values())
                        .any(|request| request.frame.seq == old.frame.seq);
                if self.snapshot_listeners
                    || !old.fully_seen(self.nodes.len())
                    || overlaps
                    || requested
                {
                    self.pending_evictions += 1;
                }
                self.forget_energy(&old);
            }
        }
        self.history.push_back(frame.clone());
        while self.history.len() > TX_HISTORY_CAP {
            self.history.pop_front();
        }
        frame
    }

    // Keep aggregate and per-owner observers in sync when speculative frames
    // are withdrawn or restored. The callback runs under the air lock.
    fn account_interference(&mut self, source: usize, channel: u32, start_ns: u64, added: bool) {
        if added {
            self.interference_drops += 1;
        } else {
            self.interference_drops -= 1;
        }
        if let Some(observer) = &self.interference_observer {
            (observer.0)(source, channel, start_ns, added);
        }
    }

    /// Remove an aborted data frame's ACK decision, including any ACKs
    /// already published by a speculative query.
    fn withdraw_aborted_request(&mut self, key: AckKey) {
        self.unresolved.remove(&key);
        if let Some(request) = self.resolved.remove(&key) {
            for ack in request.acks.into_iter().filter(|a| !a.withdrawn) {
                if let Ok(j) = self.frames.binary_search_by_key(&ack.seq, |p| p.frame.seq) {
                    let p = &self.frames[j];
                    if self.observed_ns > p.frame.start_ns
                        || p.seen_count > usize::from(p.audience.is_none())
                    {
                        self.late_publications += 1;
                    }
                    let frame = self.frames[j].frame.clone();
                    if frame.dropped_by_interference {
                        self.account_interference(
                            frame.source,
                            frame.channel,
                            frame.start_ns,
                            false,
                        );
                    }
                    self.frames[j].cancelled = true;
                    self.history.retain(|f| f.seq != ack.seq);
                } else {
                    self.late_publications += 1;
                }
            }
        }
    }

    /// See [`Ieee802154AirBus::set_filter`] (`at_ns` = `None`) and
    /// [`Ieee802154AirBus::set_filter_at`].
    fn set_filter(&mut self, node: usize, f: &RxFilter, at_ns: Option<u64>) {
        let Some(old) = self.nodes.get(node).cloned() else {
            return;
        };
        let timed = at_ns.is_some() || !self.rx_history[node].is_empty();
        if !timed && old == *f {
            return;
        }
        let old_channels = timed.then(|| self.ack_channels(node));
        match at_ns {
            None => {
                self.rx_history[node].clear();
                self.rx_since[node] = 0;
                self.nodes[node] = f.clone();
            }
            Some(at) => {
                // Before the watermark, or before the end of an ACK decision
                // already forgotten (beyond the retained depth), the setting
                // cannot be applied to the decisions it can change.
                let mut late = at < self.settled_ns || at < self.forgotten_end_ns;
                // A reception this radio already consumed was decided from
                // the settings in effect until `heard_end`.
                let heard_end = self.heard_end_ns[node];
                let consumed: Option<Vec<RxFilter>> = (at < heard_end).then(|| {
                    self.rx_states(node, at, heard_end)
                        .into_iter()
                        .cloned()
                        .collect()
                });
                // SFD also depends on listening and channel over its observed
                // frame prefix. Capture only the bounded retained windows.
                let sfd_before: Vec<_> = self
                    .observations
                    .iter()
                    .filter(|o| o.sfd && o.node == node && at < o.to_ns)
                    .map(|o| {
                        (
                            o.from_ns.max(at),
                            o.to_ns,
                            o.channel,
                            self.sfd_rx_states(node, o.from_ns.max(at), o.to_ns, Some(o.channel)),
                        )
                    })
                    .collect();
                let forgotten_before = self
                    .sfd_observations_forgotten
                    .filter(|&(_, to)| at < to)
                    .map(|(from, to)| {
                        (
                            from.max(at),
                            to,
                            self.sfd_rx_states(node, from.max(at), to, None),
                        )
                    });
                let history = &mut self.rx_history[node];
                if self.rx_since[node] >= at {
                    // Replace the settings published for `at` and later.
                    while history.last().is_some_and(|&(t, _)| t >= at) {
                        history.pop();
                    }
                    match history.pop() {
                        Some((since, before)) => {
                            self.rx_since[node] = since;
                            self.nodes[node] = before;
                        }
                        None => {
                            self.rx_since[node] = at;
                            self.nodes[node] = f.clone();
                        }
                    }
                }
                if self.nodes[node] != *f {
                    let since = std::mem::replace(&mut self.rx_since[node], at);
                    let before = std::mem::replace(&mut self.nodes[node], f.clone());
                    self.rx_history[node].push((since, before));
                }
                // Changed settings over a consumed reception: the radio
                // already acted on the old result (its RX FIFO).
                if let Some(before) = consumed {
                    late |= self
                        .rx_states(node, at, heard_end)
                        .into_iter()
                        .ne(before.iter());
                }
                late |= sfd_before.iter().any(|(from, to, channel, before)| {
                    self.sfd_rx_states(node, *from, *to, Some(*channel)) != *before
                });
                if let Some((from, to, before)) = forgotten_before {
                    late |= self.sfd_rx_states(node, from, to, None) != before;
                }
                if late {
                    self.late_publications += 1;
                }
                let stale = self.stale_history(node, self.history_horizon_ns());
                self.rx_history[node].drain(..stale);
                let excess = self.rx_history[node].len().saturating_sub(MAX_RX_HISTORY);
                if excess > 0 {
                    self.rx_history[node].drain(..excess);
                    self.history_evictions += excess as u64;
                }
            }
        }
        let new = self.nodes[node].clone();
        if self.snapshot_listeners {
            let (was, is) = (old.listening, new.listening);
            if was && (!is || old.channel != new.channel) {
                if let Some(listeners) = self.listeners.get_mut(&old.channel) {
                    listeners.remove(&node);
                    if listeners.is_empty() {
                        self.listeners.remove(&old.channel);
                    }
                }
            }
            if is && (!was || old.channel != new.channel) {
                self.listeners.entry(new.channel).or_default().insert(node);
            }
        }
        let channel =
            |f: &RxFilter| (f.listening && f.frame_filter && f.autoack).then_some(f.channel);
        match old_channels {
            // Untimed: only the latest settings can ACK.
            None => {
                let (old, new) = (channel(&old), channel(&new));
                self.update_ack_candidates(node, old.as_slice(), new.as_slice());
            }
            Some(old) => {
                let new = self.ack_channels(node);
                self.update_ack_candidates(node, &old, &new);
            }
        }
        // A timed setting published after ACKs it can change were decided:
        // decide them again, as a late transmission does.
        if let Some(at) = at_ns {
            if at < self.resolved_max_end {
                self.revise_acks_after(at);
            }
        }
    }

    /// Snapshot mode: the listening endpoints on `channel` now.
    fn listener_snapshot(&self, channel: u32) -> Option<Vec<usize>> {
        self.snapshot_listeners.then(|| {
            self.listeners
                .get(&channel)
                .into_iter()
                .flat_map(|ids| ids.iter().copied())
                .collect()
        })
    }

    /// Keep acquisition dependencies on the same channel as each live frame.
    /// Unresolved and revisable ACK requests also need their data and its
    /// predecessors. Resolved requests expire at the watermark or depth limit.
    /// A reverse sweep finds the transitive overlap chains without repeatedly
    /// rescanning the queue, and without joining unrelated channels.
    fn reclaim(&mut self, now_ns: u64) {
        // No frame can be reclaimed before its end, even without listeners.
        // Synchronized bursts normally hit this path until the next round.
        if self.earliest_end.is_none_or(|end| now_ns < end) {
            return;
        }
        let nodes = self.nodes.len();
        let mut order: Vec<usize> = (0..self.frames.len()).collect();
        order.sort_unstable_by_key(|&i| std::cmp::Reverse(self.frames[i].frame.start_ns));
        let requests: HashSet<u64> = self
            .unresolved
            .values()
            .chain(self.resolved.values())
            .map(|request| request.frame.seq)
            .collect();
        let mut floors = BTreeMap::<u32, u64>::new();
        let mut keep = vec![false; self.frames.len()];
        for &i in &order {
            let p = &self.frames[i];
            let f = &p.frame;
            let requested = requests.contains(&f.seq);
            let live = !p.fully_seen(nodes) || f.end_ns > now_ns || requested;
            let dependency = !p.cancelled
                && floors
                    .get(&f.channel)
                    .is_some_and(|&floor| f.end_ns > floor);
            if live || dependency {
                keep[i] = true;
                let delimiter = f.start_ns.saturating_add(SFD_NS);
                floors
                    .entry(f.channel)
                    .and_modify(|floor| *floor = (*floor).min(delimiter))
                    .or_insert(delimiter);
            }
        }
        if self.phy.is_some() {
            // Capture and half-duplex decisions need overlapping energy even
            // when its transmitter used another channel. These are direct
            // dependencies, not new acquisition chains on that channel.
            let mut intervals: Vec<(u64, u64)> = order
                .iter()
                .copied()
                .filter(|&i| keep[i])
                .map(|i| (self.frames[i].frame.start_ns, self.frames[i].frame.end_ns))
                .collect();
            intervals.sort_unstable();
            let mut merged: Vec<(u64, u64)> = Vec::new();
            for (start, end) in intervals {
                if let Some(last) = merged.last_mut() {
                    if start <= last.1 {
                        last.1 = last.1.max(end);
                        continue;
                    }
                }
                merged.push((start, end));
            }
            for (i, pending) in self.frames.iter().enumerate() {
                let f = &pending.frame;
                let overlap = merged.partition_point(|&(_, end)| end <= f.start_ns);
                if f.end_ns > self.newest_start_ns.saturating_sub(MAX_PPDU_NS)
                    || merged
                        .get(overlap)
                        .is_some_and(|&(start, _)| start < f.end_ns)
                {
                    keep[i] = true;
                }
            }
        }
        let mut i = 0;
        self.retain_frames(|_| {
            let retain = keep[i];
            i += 1;
            retain
        });
    }

    /// Keep the frames that `keep` selects; record the energy of the others.
    fn retain_frames(&mut self, mut keep: impl FnMut(&PendingFrame) -> bool) {
        let mut dropped_end = 0;
        self.earliest_end = None;
        self.frames.retain(|pending| {
            let kept = keep(pending);
            if kept {
                let end = pending.frame.end_ns;
                self.earliest_end = Some(self.earliest_end.unwrap_or(end).min(end));
            } else if !pending.cancelled {
                dropped_end = dropped_end.max(pending.frame.end_ns);
            }
            kept
        });
        if self.phy.is_some() && dropped_end > self.settled_ns {
            self.energy_forgotten_end_ns = self.energy_forgotten_end_ns.max(dropped_end);
        }
        if dropped_end > self.settled_ns {
            self.sfd_forgotten_end_ns = self.sfd_forgotten_end_ns.max(dropped_end);
        }
    }

    /// Record the loss of energy and possible SFD acquisition history.
    fn forget_energy(&mut self, old: &PendingFrame) {
        if !old.cancelled && old.frame.end_ns > self.settled_ns {
            self.sfd_forgotten_end_ns = self.sfd_forgotten_end_ns.max(old.frame.end_ns);
        }
        if self.phy.is_some() && !old.cancelled && old.frame.end_ns > self.settled_ns {
            self.energy_forgotten_end_ns = self.energy_forgotten_end_ns.max(old.frame.end_ns);
        }
    }

    /// Whether a transmission overlaps a completed receiver decision. A
    /// same-channel frame can change acquisition on either air model; with a
    /// link budget, half duplex at the source can change it on any channel.
    fn overlaps_decided(&self, source: usize, channel: u32, start_ns: u64, end_ns: u64) -> bool {
        if start_ns >= self.decided_until {
            return false;
        }
        self.frames.iter().any(|p| {
            let o = &p.frame;
            p.decided
                && !p.cancelled
                && o.source != source
                && o.start_ns < end_ns
                && start_ns < o.end_ns
                && (o.channel == channel || (self.phy.is_some() && !p.unseen_by(source)))
        })
    }

    /// Record a carrier, SFD, RSSI or CCA result of `node` on `channel` over
    /// `[from_ns, to_ns)`. A window that ends by the watermark needs no
    /// record: a transmission that overlaps it is late anyway.
    fn observe(&mut self, node: usize, channel: u32, from_ns: u64, to_ns: u64, sfd: bool) {
        if to_ns <= self.settled_ns || from_ns >= to_ns {
            return;
        }
        // Repeated polls of one radio over one window merge.
        if let Some(last) = self.observations.back_mut() {
            if last.node == node
                && last.channel == channel
                && last.sfd == sfd
                && from_ns <= last.to_ns
                && last.from_ns <= to_ns
            {
                last.from_ns = last.from_ns.min(from_ns);
                last.to_ns = last.to_ns.max(to_ns);
                return;
            }
        }
        self.observations.push_back(Observation {
            node,
            channel,
            from_ns,
            to_ns,
            sfd,
        });
        while self.observations.len() > MAX_OBSERVATIONS {
            if let Some(old) = self.observations.pop_front() {
                let (from, to) = self
                    .observations_forgotten
                    .unwrap_or((old.from_ns, old.to_ns));
                self.observations_forgotten = Some((from.min(old.from_ns), to.max(old.to_ns)));
                if old.sfd {
                    let (from, to) = self
                        .sfd_observations_forgotten
                        .unwrap_or((old.from_ns, old.to_ns));
                    self.sfd_observations_forgotten =
                        Some((from.min(old.from_ns), to.max(old.to_ns)));
                }
            }
        }
    }

    /// Whether a transmission from `source` on `channel` over
    /// `[start_ns, end_ns)` overlaps a carrier, SFD, RSSI or CCA result that
    /// another radio able to hear it already obtained without it. Past the
    /// retained depth, any transmission that overlaps the span of the
    /// dropped observations counts.
    fn overlaps_observed(&self, source: usize, channel: u32, start_ns: u64, end_ns: u64) -> bool {
        self.observations_forgotten
            .is_some_and(|(from, to)| start_ns < to && from < end_ns)
            || self.observations.iter().any(|o| {
                start_ns < o.to_ns
                    && o.from_ns < end_ns
                    && ((o.sfd && self.phy.is_some() && o.node == source)
                        || (o.node != source
                            && o.channel == channel
                            && (self.phy.is_none()
                                || self.rx_power(source, o.node, start_ns).is_some())))
            })
    }

    /// Calibrated signal level at `to` from `from`; `None` = disconnected.
    fn rx_power(&self, from: usize, to: usize, at_ns: u64) -> Option<i32> {
        let phy = self.phy.as_ref()?;
        if from == to {
            return None;
        }
        let temporary = phy
            .loss_windows
            .get(&(from, to))
            .filter(|(range, _)| range.contains(&at_ns))
            .map(|(_, loss)| loss);
        let loss = match temporary.or_else(|| phy.path_loss_db.get(&(from, to))) {
            Some(&loss) => loss,
            None => {
                let from_group = (*phy.groups.get(from)?)?;
                let to_group = (*phy.groups.get(to)?)?;
                *phy.group_path_loss_db.get(&(from_group, to_group))?
            }
        };
        let tx = phy.radios.get(from)?.as_ref()?.tx_power_dbm;
        Some(i32::from(tx) - i32::from(loss))
    }

    fn radio(&self, node: usize) -> Option<&RadioPhy> {
        self.phy.as_ref()?.radios.get(node)?.as_ref()
    }

    /// Peak sum of simultaneously active energy at `rx` on `channel`
    /// over `[from_ns, to_ns)`, in dBm, or `None` if there is no energy.
    /// The sum is taken per overlap interval: two frames that never overlap
    /// each other never add. Disconnected and withdrawn frames carry no
    /// energy; `skip` excludes further frames (the wanted signal).
    fn peak_energy(
        &self,
        rx: usize,
        channel: u32,
        (from_ns, to_ns): (u64, u64),
        skip: impl Fn(&AirFrame) -> bool,
    ) -> Option<f64> {
        let mut signals = Vec::new();
        for pending in self.frames.iter().filter(|p| !p.cancelled) {
            let f = &pending.frame;
            if f.source == rx
                || f.channel != channel
                || f.end_ns <= from_ns
                || f.start_ns >= to_ns
                || skip(f)
            {
                continue;
            }
            if let Some(power) = self.rx_power(f.source, rx, f.start_ns) {
                signals.push((f.start_ns.max(from_ns), f.end_ns.min(to_ns), power));
            }
        }
        // Scaling by the strongest signal keeps every linear level finite,
        // even at the accepted i16 power boundaries.
        let reference = signals.iter().map(|&(_, _, power)| power).max()?;
        let mut edges: Vec<(u64, f64)> = Vec::with_capacity(signals.len() * 2);
        for (start, end, power) in signals {
            let level = libm::pow(10.0, (f64::from(power) - f64::from(reference)) / 10.0);
            edges.push((start, level));
            edges.push((end, -level));
        }
        // Half-open intervals: at one instant, ends apply before starts.
        edges.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.total_cmp(&b.1)));
        let mut sum = 0.0_f64;
        let mut peak = 0.0_f64;
        for (_, level) in edges {
            sum += level;
            peak = peak.max(sum);
        }
        Some(f64::from(reference) + 10.0 * libm::log10(peak))
    }

    /// CCA mode 1 at `node` over `[from_ns, to_ns)`: ideal air is busy for
    /// any overlapping frame from another radio; link-budget mode is busy
    /// when the summed concurrent energy reaches the radio's CCA threshold.
    fn energy_busy(&self, node: usize, channel: u32, from_ns: u64, to_ns: u64) -> bool {
        if self.phy.is_none() {
            return self.frames.iter().any(|p| {
                let f = &p.frame;
                !p.cancelled
                    && f.source != node
                    && f.channel == channel
                    && f.start_ns < to_ns
                    && from_ns < f.end_ns
            });
        }
        self.radio(node).is_some_and(|radio| {
            self.peak_energy(node, channel, (from_ns, to_ns), |_| false)
                .is_some_and(|peak| peak >= f64::from(radio.cca_threshold_dbm))
        })
    }

    /// Packet-level reception decision for `f` at `rx`: sensitivity, then
    /// capture against the peak linear sum of same-channel energy that is
    /// on the air simultaneously during `f`. Not DSSS chip decoding. Ideal
    /// air decodes everything not withdrawn.
    fn decodes(&self, f: &AirFrame, rx: usize, cancelled: bool) -> bool {
        self.decodes_until(f, rx, cancelled, f.end_ns)
    }

    /// Apply the same RF model to the portion of a frame observed so far.
    fn decodes_until(&self, f: &AirFrame, rx: usize, cancelled: bool, end_ns: u64) -> bool {
        if cancelled {
            return false;
        }
        let Some(phy) = &self.phy else {
            return true;
        };
        let (Some(radio), Some(signal)) = (self.radio(rx), self.rx_power(f.source, rx, f.start_ns))
        else {
            return false;
        };
        if signal < i32::from(radio.sensitivity_dbm) {
            return false;
        }
        if self.transmitting_during(rx, f.start_ns, end_ns) {
            return false;
        }
        let interference =
            self.peak_energy(rx, f.channel, (f.start_ns, end_ns), |o| o.seq == f.seq);
        interference.is_none_or(|peak| f64::from(signal) - peak >= phy.capture_margin_db)
    }

    fn transmitting_during(&self, rx: usize, start_ns: u64, end_ns: u64) -> bool {
        self.frames.iter().any(|p| {
            let o = &p.frame;
            !p.cancelled
                // Any channel: a transmitting radio cannot receive at all.
                && o.source == rx
                && o.start_ns < end_ns
                && start_ns < o.end_ns
        })
    }

    fn decodes_pending(&self, index: usize, rx: usize) -> bool {
        let p = &self.frames[index];
        self.decodes(&p.frame, rx, p.cancelled)
    }

    /// Reconstruct the receiver's acquisition in delimiter order. When a
    /// target is supplied, report whether that particular frame acquired.
    fn acquisition(&self, node: usize, channel: u32, now_ns: u64, target: Option<u64>) -> bool {
        // Reconstruct acquisitions in delimiter order, independent of poll
        // cadence and publication order. The overlap chain remains in the
        // bounded frame queue until it can no longer affect a live frame.
        let mut candidates: Vec<_> = self
            .frames
            .iter()
            .filter(|pending| {
                let f = &pending.frame;
                f.source != node
                    && f.channel == channel
                    && f.start_ns.saturating_add(SFD_NS) <= now_ns
            })
            .collect();
        candidates.sort_unstable_by_key(|p| (p.frame.start_ns, p.frame.source, p.frame.seq));
        let mut locked_until = 0;
        for pending in candidates {
            let f = &pending.frame;
            let delimiter = f.start_ns.saturating_add(SFD_NS);
            if delimiter < locked_until
                || delimiter >= f.end_ns
                || !self
                    .rx_states(node, f.start_ns, delimiter.saturating_add(1))
                    .iter()
                    .all(|s| s.listening && s.channel == channel)
                || !self.decodes_until(f, node, pending.cancelled, delimiter)
                || (self.phy.is_some()
                    && self.transmitting_during(node, f.start_ns, delimiter.saturating_add(1)))
            {
                continue;
            }
            if target == Some(f.seq) {
                return true;
            }
            locked_until = f.end_ns;
            for (at, (listening, _)) in
                self.sfd_rx_states(node, f.start_ns, f.end_ns, Some(channel))
            {
                if !listening {
                    locked_until = locked_until.min(at);
                    break;
                }
            }
            if self.phy.is_some() {
                for other in &self.frames {
                    let tx = &other.frame;
                    if !other.cancelled
                        && tx.source == node
                        && tx.start_ns < locked_until
                        && tx.end_ns > f.start_ns
                    {
                        locked_until = locked_until.min(tx.start_ns);
                    }
                }
            }
        }
        target.is_none() && now_ns < locked_until
    }

    /// The receive settings of `node` in effect at some time in
    /// `[from_ns, to_ns)`, oldest first. Settings before the oldest retained
    /// entry are that entry's.
    fn rx_states(&self, node: usize, from_ns: u64, to_ns: u64) -> Vec<&RxFilter> {
        let current = (self.rx_since[node], &self.nodes[node]);
        let entries: Vec<(u64, &RxFilter)> = self.rx_history[node]
            .iter()
            .map(|(t, f)| (*t, f))
            .chain(std::iter::once(current))
            .collect();
        let first = entries
            .iter()
            .rposition(|&(t, _)| t <= from_ns)
            .unwrap_or(0);
        entries[first..]
            .iter()
            .enumerate()
            .filter(|&(k, &(t, _))| k == 0 || t < to_ns)
            .map(|(_, &(_, f))| f)
            .collect()
    }

    /// Only listening and channel affect SFD; ignore unrelated filter fields.
    fn sfd_rx_states(
        &self,
        node: usize,
        from_ns: u64,
        to_ns: u64,
        channel: Option<u32>,
    ) -> Vec<(u64, (bool, u32))> {
        let project = |f: &RxFilter| match channel {
            Some(channel) => (f.listening && f.channel == channel, 0),
            None => (f.listening, f.channel),
        };
        let initial = project(self.rx_states(node, from_ns, from_ns + 1)[0]);
        let mut states = vec![(from_ns, initial)];
        for (at, filter) in self.rx_history[node]
            .iter()
            .map(|(at, filter)| (*at, filter))
            .chain(std::iter::once((self.rx_since[node], &self.nodes[node])))
        {
            let value = project(filter);
            if from_ns < at && at < to_ns && states.last().unwrap().1 != value {
                states.push((at, value));
            }
        }
        states
    }

    /// Whether radio `rx` listened on `f`'s channel with a filter that
    /// accepts `f` from the first bit to the last bit.
    fn heard_throughout(&self, f: &AirFrame, rx: usize) -> bool {
        let hears =
            |s: &RxFilter| s.listening && s.channel == f.channel && filter(s, &f.mpdu).accepted;
        if self.rx_history[rx].is_empty() {
            return hears(&self.nodes[rx]);
        }
        self.rx_states(rx, f.start_ns, f.end_ns)
            .into_iter()
            .all(hears)
    }

    /// The hardware ACK decision of radio `rx` for data frame `f`, from what
    /// actually happened at `rx` while `f` was on the air: `rx` listened on
    /// the channel with AUTOACK accepting `f` from the first bit to the last
    /// bit, and decoded it. Returns the ACK's frame-pending bit.
    fn ack_from(&self, f: &AirFrame, rx: usize) -> Option<bool> {
        let acks = |s: &RxFilter| s.listening && s.channel == f.channel && filter(s, &f.mpdu).ack;
        let pending = if self.rx_history[rx].is_empty() {
            // One setting for all time: the common case.
            let s = &self.nodes[rx];
            acks(s).then_some(s.ack_pending)?
        } else {
            let states = self.rx_states(rx, f.start_ns, f.end_ns);
            states
                .iter()
                .all(|s| acks(s))
                .then(|| states.last().is_some_and(|s| s.ack_pending))?
        };
        (self.decodes(f, rx, false)
            && self.acquisition(
                rx,
                f.channel,
                f.start_ns.saturating_add(SFD_NS),
                Some(f.seq),
            ))
        .then_some(pending)
    }

    /// Receive settings older than this decide no future ACK, reception or
    /// SFD acquisition: before the watermark and the first bit of every
    /// retained ACK request and frame, including SFD overlap history.
    fn history_horizon_ns(&self) -> u64 {
        let first = |m: &BTreeMap<AckKey, AckRequest>| {
            m.keys().next().map(|k| k.0.saturating_sub(ACK_LOOKBACK_NS))
        };
        let retained_frame = self
            .frames
            .iter()
            .map(|pending| pending.frame.start_ns)
            .min();
        [
            first(&self.unresolved),
            first(&self.resolved),
            retained_frame,
        ]
        .into_iter()
        .flatten()
        .fold(self.settled_ns, u64::min)
    }

    /// Channels on which `node` can ACK at some retained time.
    fn ack_channels(&self, node: usize) -> Vec<u32> {
        let mut channels: Vec<u32> = self.rx_history[node]
            .iter()
            .map(|(_, f)| f)
            .chain(std::iter::once(&self.nodes[node]))
            .filter(|f| f.listening && f.frame_filter && f.autoack)
            .map(|f| f.channel)
            .collect();
        channels.sort_unstable();
        channels.dedup();
        channels
    }

    fn update_ack_candidates(&mut self, node: usize, old: &[u32], new: &[u32]) {
        for channel in old.iter().filter(|c| !new.contains(c)) {
            if let Some(candidates) = self.ack_candidates.get_mut(channel) {
                candidates.remove(&node);
                if candidates.is_empty() {
                    self.ack_candidates.remove(channel);
                }
            }
        }
        for &channel in new.iter().filter(|c| !old.contains(c)) {
            self.ack_candidates.entry(channel).or_default().insert(node);
        }
    }

    /// Number of oldest settings of `node` superseded by `horizon_ns`.
    fn stale_history(&self, node: usize, horizon_ns: u64) -> usize {
        let history = &self.rx_history[node];
        let next_since = |k: usize| history.get(k + 1).map_or(self.rx_since[node], |e| e.0);
        (0..history.len())
            .take_while(|&k| next_since(k) <= horizon_ns)
            .count()
    }

    /// Forget receive settings of `node` superseded before `horizon_ns`.
    fn prune_history(&mut self, node: usize, horizon_ns: u64) {
        let stale = self.stale_history(node, horizon_ns);
        if stale == 0 {
            return;
        }
        let old = self.ack_channels(node);
        self.rx_history[node].drain(..stale);
        let new = self.ack_channels(node);
        self.update_ack_candidates(node, &old, &new);
    }

    /// Decide every ACK that starts at or before `now_ns`, in ACK start
    /// order. Under conservative stepping every radio's clock has passed a
    /// data frame's last bit before any radio reaches its ACK start, so the
    /// receivers' settings over the frame and every overlapping frame are
    /// known. An ACK decided earlier carries its energy into later decisions.
    fn resolve_due(&mut self, now_ns: u64) {
        self.resolved_ns = self.resolved_ns.max(now_ns);
        while let Some(entry) = self.unresolved.first_entry() {
            if entry.key().0 > now_ns {
                break;
            }
            let (key, mut request) = entry.remove_entry();
            self.decide_acks(&mut request);
            self.keep_resolved(key, request);
        }
        self.forget_settled();
    }

    fn keep_resolved(&mut self, key: AckKey, request: AckRequest) {
        self.resolved_max_end = self.resolved_max_end.max(request.frame.end_ns);
        self.resolved.insert(key, request);
        while self.resolved.len() > self.burst_depth.unwrap_or(AIR_DEPTH) {
            self.forget_first_resolved();
        }
    }

    fn forget_first_resolved(&mut self) {
        if let Some((_, r)) = self.resolved.pop_first() {
            self.forgotten_end_ns = self.forgotten_end_ns.max(r.frame.end_ns);
        }
    }

    /// Forget decided requests that no permitted late transmission can
    /// revise: the caller's watermark says every later frame starts at or
    /// after `settled_ns`, so a data frame that ended by then is final.
    /// Query and transmission times prove nothing about later publications.
    fn forget_settled(&mut self) {
        // Keys are in ACK start order, which is data end order.
        while self
            .resolved
            .first_key_value()
            .is_some_and(|(_, r)| r.frame.end_ns <= self.settled_ns)
        {
            self.forget_first_resolved();
        }
    }

    /// Push the ACKs of `request`'s data frame. Deciding a request again
    /// also withdraws, restores or rewrites (frame-pending bit) the ACKs
    /// decided before, so the result equals a decision made in order. A
    /// change that a radio cannot follow counts as a late publication: an
    /// ACK some radio already consumed, or an ACK whose start some radio
    /// already observed the air past (a sender that saw no ACK in time).
    fn decide_acks(&mut self, request: &mut AckRequest) {
        let f = request.frame.clone();
        let dsn = f.mpdu.get(2).copied().unwrap_or(0);
        let ack_start = f.end_ns + TURNAROUND_NS;
        let observed = self.observed_ns > ack_start;
        // The request is out of `unresolved` and `resolved` while it is
        // decided: keep the settings in effect from its first bit.
        let horizon = self.history_horizon_ns().min(f.start_ns);
        let mut candidates: Vec<usize> = self
            .ack_candidates
            .get(&f.channel)
            .into_iter()
            .flat_map(|ids| ids.iter().copied())
            .filter(|&i| i != f.source)
            .collect();
        // A radio that ACKed before can withdraw its ACK even when its
        // retained settings no longer make it a candidate.
        candidates.extend(request.acks.iter().map(|a| a.source));
        candidates.sort_unstable();
        candidates.dedup();
        for rx in candidates {
            self.prune_history(rx, horizon);
            let ack = self.ack_from(&f, rx);
            let Some(k) = request.acks.iter().position(|a| a.source == rx) else {
                let Some(pending) = ack else {
                    continue;
                };
                if observed {
                    self.late_publications += 1;
                }
                // Snapshot mode: the data frame's audience that still
                // listens; a radio that slept since abandoned the ACK.
                let audience: Option<Vec<usize>> = request.listeners.as_ref().map(|ids| {
                    let now = self.listeners.get(&f.channel);
                    ids.iter()
                        .copied()
                        .filter(|id| now.is_some_and(|l| l.contains(id)))
                        .collect()
                });
                let pushed = self.push(
                    rx,
                    f.channel,
                    ack_mpdu(dsn, pending),
                    ack_start,
                    Some(f.seq),
                    audience.as_deref(),
                );
                request.acks.push(SentAck {
                    source: rx,
                    seq: pushed.seq,
                    withdrawn: false,
                    pending,
                });
                continue;
            };
            let last = request.acks[k];
            if last.withdrawn == ack.is_none() && ack.is_none_or(|p| p == last.pending) {
                continue;
            }
            // Frames are kept in seq order. `Err` = reclaimed after every
            // radio consumed it as last decided: the air cannot change it
            // any more.
            let Ok(i) = self.frames.binary_search_by_key(&last.seq, |p| p.frame.seq) else {
                self.late_publications += 1;
                continue;
            };
            request.acks[k].withdrawn = ack.is_none();
            if let Some(pending) = ack {
                request.acks[k].pending = pending;
            }
            let p = &self.frames[i];
            if observed || p.seen_count > usize::from(p.audience.is_none()) {
                self.late_publications += 1;
            }
            let seq = last.seq;
            match ack {
                None => {
                    let frame = self.frames[i].frame.clone();
                    if frame.dropped_by_interference {
                        self.account_interference(
                            frame.source,
                            frame.channel,
                            frame.start_ns,
                            false,
                        );
                    }
                    self.frames[i].cancelled = true;
                    // The trace never reports an ACK that the radio did not send.
                    self.history.retain(|h| h.seq != seq);
                }
                Some(pending) => {
                    let restored = std::mem::take(&mut self.frames[i].cancelled);
                    self.frames[i].frame.mpdu = ack_mpdu(dsn, pending);
                    let frame = self.frames[i].frame.clone();
                    if restored {
                        if frame.dropped_by_interference {
                            self.account_interference(
                                frame.source,
                                frame.channel,
                                frame.start_ns,
                                true,
                            );
                        }
                        self.history.push_back(frame);
                        while self.history.len() > TX_HISTORY_CAP {
                            self.history.pop_front();
                        }
                    } else if let Some(h) = self.history.iter_mut().find(|h| h.seq == seq) {
                        *h = frame;
                    }
                }
            }
        }
    }

    /// A transmission pushed after ACKs that it can change were decided (not
    /// conservative stepping): decide again, in order, every retained request
    /// whose data ends after `start_ns`, and every late undecided one.
    fn revise_acks_after(&mut self, start_ns: u64) {
        let resolved_ns = self.resolved_ns;
        let mut keys: Vec<AckKey> = self
            .resolved
            .iter()
            .filter(|(_, r)| r.frame.end_ns > start_ns)
            .map(|(&k, _)| k)
            .chain(
                self.unresolved
                    .range(..=(resolved_ns, u64::MAX))
                    .map(|(&k, _)| k),
            )
            .collect();
        keys.sort_unstable();
        for key in keys {
            // Keep the other requests visible to eviction and history tracking
            // while this decision may push new ACK frames.
            let Some(mut request) = self
                .resolved
                .remove(&key)
                .or_else(|| self.unresolved.remove(&key))
            else {
                // An earlier decision may have exhausted the retention depth.
                continue;
            };
            self.decide_acks(&mut request);
            self.keep_resolved(key, request);
        }
    }
}

/// A shared 802.15.4 air. Radios holding clones of one bus hear each other;
/// separate buses are isolated.
#[derive(Debug, Clone, Default)]
pub struct Ieee802154AirBus {
    inner: Arc<Mutex<Air>>,
}

impl Ieee802154AirBus {
    pub fn new() -> Self {
        Self::default()
    }

    /// Opt in to a sparse audience captured from listening endpoints on the
    /// channel when each data or generated ACK frame is pushed. This is for
    /// behavioral workloads that publish receiver state before transmission
    /// and advance transmission/receive observations monotonically per bus.
    /// Sleeping or later-registered endpoints cannot consume earlier frames.
    ///
    /// Receiver changes after a push do not revise that frame's audience. A
    /// generated ACK's audience is the data frame's audience (captured at
    /// data push time) that still listens when the ACK is decided.
    /// This mode must not be used to claim native asynchronous RX fidelity.
    /// The default constructor retains the native integration's legacy mode.
    pub fn with_listening_snapshot() -> Self {
        Self::with_snapshot_burst(0)
    }

    /// Snapshot mode with room for one data frame and ACK per simultaneous
    /// sender. Limit retained frames and ACK decisions to 2048 each. Larger
    /// bursts still report evictions rather than allocating without bound.
    pub fn with_snapshot_burst(senders: usize) -> Self {
        Self {
            inner: Arc::new(Mutex::new(Air {
                snapshot_listeners: true,
                burst_depth: Some(senders.saturating_mul(2).clamp(AIR_DEPTH, 2048)),
                ..Air::default()
            })),
        }
    }

    /// Ideal air replaced by an explicit link budget (see [`RadioPhy`]).
    pub fn with_link_budget(capture_margin_db: f64) -> Self {
        let air = Self::new();
        air.enable_link_budget(capture_margin_db)
            .expect("valid capture margin");
        air
    }

    /// Opt in to the link budget before the first transmission. Every radio
    /// starts disconnected until [`Self::set_radio_phy`] and
    /// [`Self::set_path_loss`] describe it.
    pub fn enable_link_budget(&self, capture_margin_db: f64) -> Result<(), &'static str> {
        if !(capture_margin_db.is_finite() && capture_margin_db >= 0.0) {
            return Err("capture margin must be finite and non-negative");
        }
        let mut air = self.inner.lock().map_err(|_| "air lock poisoned")?;
        if air.next_seq != 0 {
            return Err("link budget is immutable after the first transmission");
        }
        let radios = vec![None; air.nodes.len()];
        let groups = vec![None; air.nodes.len()];
        air.phy = Some(LinkBudget {
            capture_margin_db,
            radios,
            path_loss_db: HashMap::new(),
            loss_windows: HashMap::new(),
            groups,
            group_path_loss_db: HashMap::new(),
        });
        Ok(())
    }

    /// Put one radio in a caller-defined propagation group (link-budget
    /// mode only). See [`Self::set_group_path_loss`]. RF settings cannot
    /// change after the first transmission; identical writes remain allowed.
    pub fn set_radio_group(&self, node: usize, group: u32) -> Result<(), &'static str> {
        let mut air = self.inner.lock().map_err(|_| "air lock poisoned")?;
        let started = air.next_seq != 0;
        let slot = air
            .phy
            .as_mut()
            .ok_or("link budget not enabled")?
            .groups
            .get_mut(node)
            .ok_or("unknown radio")?;
        if started && *slot != Some(group) {
            return Err("RF configuration is immutable after the first transmission");
        }
        *slot = Some(group);
        Ok(())
    }

    /// Set the directed path loss in dB from every radio of `from` to every
    /// other radio of `to` (`from == to` is the loss inside one group). A
    /// per-pair [`Self::set_path_loss`] entry takes precedence. Unset group
    /// pairs stay disconnected. Changes are rejected after the first
    /// transmission; identical writes remain allowed.
    pub fn set_group_path_loss(
        &self,
        from: u32,
        to: u32,
        loss_db: i16,
    ) -> Result<(), &'static str> {
        if loss_db < 0 {
            return Err("invalid group path loss");
        }
        let mut air = self.inner.lock().map_err(|_| "air lock poisoned")?;
        let started = air.next_seq != 0;
        let phy = air.phy.as_mut().ok_or("link budget not enabled")?;
        if started && phy.group_path_loss_db.get(&(from, to)) != Some(&loss_db) {
            return Err("RF configuration is immutable after the first transmission");
        }
        phy.group_path_loss_db.insert((from, to), loss_db);
        Ok(())
    }

    /// Set one radio's RF characteristics (link-budget mode only). Changes
    /// are rejected after the first transmission; identical writes are allowed.
    pub fn set_radio_phy(&self, node: usize, spec: RadioPhy) -> Result<(), &'static str> {
        let mut air = self.inner.lock().map_err(|_| "air lock poisoned")?;
        let started = air.next_seq != 0;
        let slot = air
            .phy
            .as_mut()
            .ok_or("link budget not enabled")?
            .radios
            .get_mut(node)
            .ok_or("unknown radio")?;
        if started && *slot != Some(spec) {
            return Err("RF configuration is immutable after the first transmission");
        }
        *slot = Some(spec);
        Ok(())
    }

    /// Set one directed link's path loss in dB (link-budget mode only). A
    /// reciprocal link needs a second call: antennas can be asymmetric.
    /// Changes are rejected after the first transmission; identical writes
    /// remain allowed.
    pub fn set_path_loss(&self, from: usize, to: usize, loss_db: i16) -> Result<(), &'static str> {
        let mut air = self.inner.lock().map_err(|_| "air lock poisoned")?;
        if from >= air.nodes.len() || to >= air.nodes.len() || from == to || loss_db < 0 {
            return Err("invalid directed link");
        }
        let started = air.next_seq != 0;
        let phy = air.phy.as_mut().ok_or("link budget not enabled")?;
        if started && phy.path_loss_db.get(&(from, to)) != Some(&loss_db) {
            return Err("RF configuration is immutable after the first transmission");
        }
        phy.path_loss_db.insert((from, to), loss_db);
        Ok(())
    }

    /// Predeclare one temporary directed link override per pair. Data and ACK
    /// frames each sample the path loss at their first bit and hold it for
    /// the entire frame. Outside the window the ordinary link rules apply.
    pub fn set_path_loss_window(
        &self,
        from: usize,
        to: usize,
        interval: std::ops::Range<u64>,
        loss_db: i16,
    ) -> Result<(), &'static str> {
        let mut air = self.inner.lock().map_err(|_| "air lock poisoned")?;
        if from >= air.nodes.len()
            || to >= air.nodes.len()
            || from == to
            || loss_db < 0
            || interval.is_empty()
        {
            return Err("invalid directed link window");
        }
        if air.next_seq != 0 {
            return Err("RF configuration is immutable after the first transmission");
        }
        let phy = air.phy.as_mut().ok_or("link budget not enabled")?;
        phy.loss_windows.insert((from, to), (interval, loss_db));
        Ok(())
    }

    /// Frames a listening receiver did not decode in link-budget mode
    /// (below sensitivity, disconnected, collided or half-duplex). Each
    /// (frame, receiver) pair counts once, when the receiver consumes it.
    pub fn link_drops(&self) -> u64 {
        self.inner
            .lock()
            .map(|air| air.link_drops)
            .unwrap_or_default()
    }

    /// Declare a half-open channel blackout [start_ns, end_ns) before the
    /// first transmission. Non-overlapping windows are kept sorted by end
    /// time. This is a deterministic fault-injection model, not an RF solver.
    pub fn add_interference_window(
        &self,
        channel: u32,
        start_ns: u64,
        end_ns: u64,
    ) -> Result<(), &'static str> {
        if channel > 127 || start_ns >= end_ns {
            return Err("invalid interference window");
        }
        let mut air = self.inner.lock().map_err(|_| "air lock poisoned")?;
        if air.next_seq != 0 {
            return Err("interference schedule is immutable after the first transmission");
        }
        if air.interference_window_count >= MAX_INTERFERENCE_WINDOWS {
            return Err("interference window capacity exceeded");
        }
        let windows = air.interference_windows.entry(channel).or_default();
        let index = windows.partition_point(|&(_, end)| end <= start_ns);
        if windows.get(index).is_some_and(|&(start, _)| start < end_ns) {
            return Err("overlapping interference windows");
        }
        windows.insert(index, (start_ns, end_ns));
        air.interference_window_count += 1;
        Ok(())
    }

    /// Currently modeled complete frames (including ACKs) suppressed by the
    /// declared windows. Speculative decisions may revise this total.
    pub fn interference_drops(&self) -> u64 {
        self.inner
            .lock()
            .map(|air| air.interference_drops)
            .unwrap_or_default()
    }

    /// Observe each frame suppressed by a declared window, including generated
    /// ACKs. The callback receives the transmitting endpoint, channel and
    /// frame start time; it runs under the air lock and must not call this bus.
    /// The final argument is true when a drop is added and false when a
    /// speculative drop is withdrawn. Install it before the first transmission.
    pub fn set_interference_observer(
        &self,
        observer: impl Fn(usize, u32, u64, bool) + Send + Sync + 'static,
    ) -> Result<(), &'static str> {
        let mut air = self.inner.lock().map_err(|_| "air lock poisoned")?;
        if air.next_seq != 0 {
            return Err("interference observer must be installed before transmission");
        }
        air.interference_observer = Some(InterferenceObserver(Box::new(observer)));
        Ok(())
    }

    /// Add a radio; returns its index, or `None` past [`MAX_NODES`].
    pub fn register(&self) -> Option<usize> {
        let mut air = self.inner.lock().ok()?;
        if air.nodes.len() >= MAX_NODES {
            return None;
        }
        air.nodes.push(RxFilter::default());
        air.rx_since.push(0);
        air.rx_history.push(Vec::new());
        air.heard_end_ns.push(0);
        if let Some(phy) = &mut air.phy {
            phy.radios.push(None);
            phy.groups.push(None);
        }
        Some(air.nodes.len() - 1)
    }

    /// Number of registered endpoints (including inactive receivers).
    pub fn registered_count(&self) -> usize {
        self.inner
            .lock()
            .map(|air| air.nodes.len())
            .unwrap_or_default()
    }

    /// Publish a radio's receive settings for every ACK decision not made
    /// yet, whatever the frame's time. Use [`Self::set_filter_at`] when the
    /// change happens at a known time.
    pub fn set_filter(&self, node: usize, f: &RxFilter) {
        if let Ok(mut air) = self.inner.lock() {
            air.set_filter(node, f, None);
        }
    }

    /// Publish a radio's receive settings in effect from `at_ns` (world
    /// time). Settings published earlier for `at_ns` or later are replaced:
    /// publish a complete schedule, the current settings first, then any
    /// settings that a known future instant changes (for example the end of
    /// an RX calibration). AUTOACK decides from the settings in effect while
    /// each frame is on the air (see [`Self::transmit`]). A setting that
    /// takes effect before the end of a data frame whose ACK is already
    /// decided makes the air decide that ACK again.
    pub fn set_filter_at(&self, node: usize, f: &RxFilter, at_ns: u64) {
        if let Ok(mut air) = self.inner.lock() {
            air.set_filter(node, f, Some(at_ns));
        }
    }

    /// Put `mpdu` (FCS included) on `channel` from `node`, its first bit at
    /// `start_ns`. Every other radio on the channel that listened from the
    /// first bit to the last bit with a filter that accepts it with AUTOACK,
    /// and decoded it, answers with an ACK 192 µs after it ends. The air
    /// makes that decision when it is first queried at or after the ACK
    /// start. Returns the frame's end time.
    pub fn transmit(&self, node: usize, channel: u32, mpdu: Vec<u8>, start_ns: u64) -> u64 {
        self.transmit_tracked(node, channel, mpdu, start_ns).0
    }

    /// Publish a frame and return its end time and an opaque cancellation handle.
    /// Pass the handle to [`Self::abort_transmission`] on this bus if the radio resets mid-frame.
    pub fn transmit_tracked(
        &self,
        node: usize,
        channel: u32,
        mpdu: Vec<u8>,
        start_ns: u64,
    ) -> (u64, Option<u64>) {
        let fallback = start_ns.saturating_add(airtime_ns(mpdu.len()));
        let Ok(mut air) = self.inner.lock() else {
            return (fallback, None);
        };
        if node >= air.nodes.len() {
            return (fallback, None);
        }
        // Before the watermark the retained history may not cover the frame;
        // with a link budget, a forgotten ACK decision cannot be revised.
        // The same holds for a frame whose energy the air already reclaimed,
        // and for a frame a receiver already decided on without this one.
        // A carrier, SFD, RSSI or CCA result already obtained over the frame
        // cannot be revised either.
        let forgotten = air.forgotten_end_ns.max(air.energy_forgotten_end_ns);
        let end = start_ns.saturating_add(airtime_ns(mpdu.len()));
        if start_ns < air.settled_ns
            || start_ns < air.sfd_forgotten_end_ns
            || air.overlaps_observed(node, channel, start_ns, end)
            || air.overlaps_decided(node, channel, start_ns, end)
            || (air.phy.is_some() && start_ns < forgotten)
        {
            air.late_publications += 1;
        }
        if air.snapshot_listeners {
            // Reclaim at the data-transmission time, never at the future
            // start of an automatically generated ACK.
            air.reclaim(start_ns);
        }
        let ack_requested = mpdu.first().is_some_and(|byte| byte & 0x20 != 0);
        let listeners = air.listener_snapshot(channel);
        let frame = air.push(node, channel, mpdu, start_ns, None, listeners.as_deref());
        let end_ns = frame.end_ns;
        let seq = frame.seq;
        // A frame blocked by a declared fault cannot produce a hardware ACK.
        if ack_requested && !frame.dropped_by_interference {
            let key = (end_ns + TURNAROUND_NS, frame.seq);
            air.unresolved.insert(
                key,
                AckRequest {
                    frame,
                    listeners,
                    acks: Vec::new(),
                },
            );
            // Bounded like the frame queue: a burst of ACK requests before
            // any time query drops the earliest undecided one, reported.
            while air.unresolved.len() > air.burst_depth.unwrap_or(AIR_DEPTH) {
                air.unresolved.pop_first();
                air.pending_evictions += 1;
            }
        }
        // A late frame can change either acquisition or RF capture, including
        // on ideal air. Revisit all affected retained ACK decisions.
        if start_ns < air.resolved_max_end {
            air.revise_acks_after(start_ns);
        }
        (end_ns, Some(seq))
    }

    /// Abort a published burst. Its emitted prefix remains as energy and may
    /// occupy a receiver's SFD, but can never be delivered or acknowledged.
    pub fn abort_transmission(&self, seq: u64, at_ns: u64) {
        let Ok(mut air) = self.inner.lock() else {
            return;
        };
        let Ok(i) = air.frames.binary_search_by_key(&seq, |p| p.frame.seq) else {
            // Retention was exhausted. Never leave a retained request able to
            // create an ACK for this incomplete transmission.
            air.late_publications += 1;
            if let Some(frame) = air.history.iter().find(|frame| frame.seq == seq).cloned() {
                if frame.dropped_by_interference {
                    air.account_interference(frame.source, frame.channel, frame.start_ns, false);
                }
                air.history.retain(|frame| frame.seq != seq);
            }
            let key = air
                .unresolved
                .keys()
                .chain(air.resolved.keys())
                .find(|key| key.1 == seq)
                .copied();
            if let Some(key) = key {
                air.withdraw_aborted_request(key);
            }
            if at_ns < air.resolved_max_end {
                air.revise_acks_after(at_ns);
            }
            return;
        };
        let frame = air.frames[i].frame.clone();
        if at_ns >= frame.end_ns || air.frames[i].incomplete {
            return;
        }
        let removed_start = at_ns.max(frame.start_ns);
        if removed_start < air.settled_ns
            || removed_start < air.forgotten_end_ns
            || removed_start < air.sfd_forgotten_end_ns
            || (air.phy.is_some() && removed_start < air.energy_forgotten_end_ns)
            || air.overlaps_observed(frame.source, frame.channel, removed_start, frame.end_ns)
            || air.overlaps_decided(frame.source, frame.channel, removed_start, frame.end_ns)
            || air.frames[i].decided
        {
            air.late_publications += 1;
        }
        if frame.dropped_by_interference {
            air.account_interference(frame.source, frame.channel, frame.start_ns, false);
        }
        air.frames[i].incomplete = true;
        air.frames[i].cancelled = at_ns <= frame.start_ns;
        air.frames[i].frame.end_ns = removed_start;
        air.earliest_end = Some(air.earliest_end.unwrap_or(removed_start).min(removed_start));
        // Trace contains only complete transmissions.
        air.history.retain(|f| f.seq != seq);
        air.withdraw_aborted_request((frame.end_ns.saturating_add(TURNAROUND_NS), seq));
        // Other data and ACK decisions may have depended on the removed tail.
        if removed_start < air.resolved_max_end {
            air.revise_acks_after(removed_start);
        }
    }

    /// Decide every hardware ACK that starts at or before `now_ns`. Queries
    /// at a time do this themselves; call it before [`Self::trace_snapshot`]
    /// to see the ACKs up to `now_ns`.
    pub fn resolve_acks(&self, now_ns: u64) {
        if let Ok(mut air) = self.inner.lock() {
            air.resolve_due(now_ns);
        }
    }

    /// Declare progress: no later [`Self::transmit`] starts, and no later
    /// [`Self::set_filter_at`] takes effect, before `ns` (world time). The
    /// air then forgets ACK decisions and receive settings that nothing
    /// published from `ns` on can change. A lockstep world passes its
    /// slowest node's time. The watermark only moves forward; a later
    /// publication before it is counted in [`Self::late_publications`].
    pub fn set_progress_watermark(&self, ns: u64) {
        if let Ok(mut air) = self.inner.lock() {
            air.settled_ns = air.settled_ns.max(ns);
            air.forget_settled();
            let settled = air.settled_ns;
            // No later frame starts before the watermark, so a frame that
            // ended by it and that every endpoint consumed can no longer
            // decide an ACK, a reception or an acquisition. Reclaim it now:
            // leaving it in the queue pins the receive-history horizon at its
            // first bit and keeps settings that the watermark already settled.
            air.reclaim(settled);
            // A transmission over a window that ends by the watermark is
            // late anyway: those records are no longer needed.
            air.observations.retain(|o| o.to_ns > settled);
            if air
                .observations_forgotten
                .is_some_and(|(_, to)| to <= settled)
            {
                air.observations_forgotten = None;
            }
            if air
                .sfd_observations_forgotten
                .is_some_and(|(_, to)| to <= settled)
            {
                air.sfd_observations_forgotten = None;
            }
        }
    }

    /// Transmissions and timed receive settings published before the
    /// progress watermark; timed settings, and link-budget transmissions,
    /// that start before the end of an ACK decision already forgotten
    /// (beyond the retained depth); link-budget transmissions that start
    /// before the end of a frame whose energy the air already reclaimed or
    /// that overlap a frame a receiver already decided on; and revised ACK
    /// decisions whose ACK some radio already consumed or whose start some
    /// radio already observed the air past; transmissions that overlap a
    /// carrier, SFD, RSSI or CCA window ([`Self::on_air`], [`Self::detects_sfd`],
    /// [`Self::on_air_rssi_dbm`], [`Self::cca_busy`]) of another radio that
    /// can hear them, or the observer's own transmission over a link-budget
    /// SFD window; transmissions starting before the end of reclaimed SFD
    /// history; and timed settings that change listening or channel over
    /// an SFD window or the settings in effect over a frame already consumed
    /// with [`Self::take_received_heard`]. Evicted SFD windows are summarized
    /// by a shared time span, so setting warnings over that span are conservative.
    /// Their effect on earlier decisions is not modelled. A nonzero value is
    /// a fidelity warning, not modelled RF behaviour.
    pub fn late_publications(&self) -> u64 {
        self.inner
            .lock()
            .map(|air| air.late_publications)
            .unwrap_or_default()
    }

    /// Timed receive settings dropped beyond the per-radio depth while a
    /// pending decision or the absence of a progress watermark still
    /// needed them. A nonzero value is a fidelity warning.
    pub fn history_evictions(&self) -> u64 {
        self.inner
            .lock()
            .map(|air| air.history_evictions)
            .unwrap_or_default()
    }

    /// Frames for `node` that ended by `now_ns`, oldest end first, each
    /// returned once. Frames that started before `listen_since_ns` (the
    /// radio was not yet listening) are consumed without being returned.
    /// This raw energy/decode API does not apply the published receive
    /// settings or acquisition; use [`Self::take_received_heard`] for a radio.
    pub fn take_received(&self, node: usize, listen_since_ns: u64, now_ns: u64) -> Vec<AirFrame> {
        self.take(node, listen_since_ns, now_ns, false)
            .into_iter()
            .map(|(frame, _)| frame)
            .collect()
    }

    /// [`Self::take_received`], each frame with whether `node` heard it
    /// throughout (see [`Self::heard_throughout`]) and acquired its SFD.
    /// The decision is made under the same lock, before the frame is consumed, while the air
    /// still keeps the receive settings it needs. A radio uses it to fill
    /// its RX FIFO.
    pub fn take_received_heard(
        &self,
        node: usize,
        listen_since_ns: u64,
        now_ns: u64,
    ) -> Vec<(AirFrame, bool)> {
        self.take(node, listen_since_ns, now_ns, true)
    }

    fn take(
        &self,
        node: usize,
        listen_since_ns: u64,
        now_ns: u64,
        with_heard: bool,
    ) -> Vec<(AirFrame, bool)> {
        let Ok(mut air) = self.inner.lock() else {
            return Vec::new();
        };
        let nodes = air.nodes.len();
        if node >= nodes {
            return Vec::new();
        }
        air.resolve_due(now_ns);
        air.observed_ns = air.observed_ns.max(now_ns);
        // Decide before marking: capture needs every overlapping frame.
        let due: Vec<(usize, bool, bool)> = (0..air.frames.len())
            .filter(|&i| {
                let p = &air.frames[i];
                p.frame.end_ns <= now_ns && p.unseen_by(node)
            })
            .map(|i| {
                let f = &air.frames[i].frame;
                let heard = with_heard
                    && air.heard_throughout(f, node)
                    && air.acquisition(
                        node,
                        f.channel,
                        f.start_ns.saturating_add(SFD_NS),
                        Some(f.seq),
                    );
                (i, air.decodes_pending(i, node), heard)
            })
            .collect();
        let mut out = Vec::new();
        let mut link_drops = 0;
        let mut heard_end = air.heard_end_ns[node];
        let link_budget = air.phy.is_some();
        let mut decided_until = air.decided_until;
        for (i, decoded, heard) in due {
            let pending = &mut air.frames[i];
            if !pending.mark_seen(node) {
                continue;
            }
            if pending.frame.dropped_by_interference
                || pending.frame.start_ns < listen_since_ns
                || pending.cancelled
                || pending.incomplete
            {
                continue;
            }
            pending.decided = true;
            decided_until = decided_until.max(pending.frame.end_ns);
            if decoded {
                if with_heard {
                    heard_end = heard_end.max(pending.frame.end_ns);
                }
                out.push((pending.frame.clone(), heard));
            } else if link_budget {
                link_drops += 1;
            }
        }
        air.decided_until = decided_until;
        air.link_drops += link_drops;
        air.heard_end_ns[node] = heard_end;
        air.reclaim(now_ns);
        out.sort_by_key(|(f, _)| (f.end_ns, f.seq));
        out
    }

    /// Whether `node`'s published receive settings (see
    /// [`Self::set_filter_at`]) listened on `frame`'s channel and accepted
    /// it from its first bit to its last bit: the same reception interval
    /// that AUTOACK decides from. The air keeps those settings only while
    /// some radio has not consumed the frame (or the watermark is before
    /// it); use [`Self::take_received_heard`] to decide on consumption.
    pub fn heard_throughout(&self, node: usize, frame: &AirFrame) -> bool {
        self.inner
            .lock()
            .is_ok_and(|air| node < air.nodes.len() && air.heard_throughout(frame, node))
    }

    /// Delivery lifecycle for endpoints that are not listening. Each entry
    /// is `(node, since_ns, now_ns)`: the endpoint has not been listening
    /// since `since_ns` and its own clock has reached `now_ns`. It can never
    /// detect a frame whose first bit is before `now_ns` and that is still
    /// on the air after `since_ns`, so those frames stop waiting for it.
    /// Frames that ended by `since_ns` stay deliverable, and frames that
    /// start at or after `now_ns` stay pending, so an endpoint whose clock
    /// is behind can still wake up in time for them. Entries for listening
    /// or unknown endpoints are ignored. Returns the released count.
    pub fn release_unheard(&self, endpoints: &[(usize, u64, u64)]) -> usize {
        let Ok(mut air) = self.inner.lock() else {
            return 0;
        };
        let mut released = 0;
        let mut clock = 0;
        for &(node, since_ns, now_ns) in endpoints {
            if air.nodes.get(node).is_none_or(|f| f.listening) {
                continue;
            }
            clock = clock.max(now_ns);
            for pending in air.frames.iter_mut() {
                let f = &pending.frame;
                if f.start_ns < now_ns && f.end_ns > since_ns && pending.unseen_by(node) {
                    released += usize::from(pending.mark_seen(node));
                }
            }
        }
        if released > 0 {
            // Frames that ended by the latest released clock and that every
            // endpoint consumed are final; reclaiming at time 0 would keep
            // them forever.
            air.reclaim(clock);
        }
        released
    }

    /// Carrier at `node` on `channel` at `now_ns`: when CCA mode 1 is busy
    /// (see [`Self::cca_busy`]), the earliest-starting audible frame from
    /// another radio, as `(start_ns, end_ns)`.
    pub fn on_air(&self, node: usize, channel: u32, now_ns: u64) -> Option<(u64, u64)> {
        let mut air = self.inner.lock().ok()?;
        air.resolve_due(now_ns);
        air.observed_ns = air.observed_ns.max(now_ns.saturating_add(1));
        air.observe(node, channel, now_ns, now_ns.saturating_add(1), false);
        if !air.energy_busy(node, channel, now_ns, now_ns.saturating_add(1)) {
            return None;
        }
        air.frames
            .iter()
            .filter(|pending| !pending.cancelled)
            .map(|pending| &pending.frame)
            .filter(|f| f.source != node && f.channel == channel)
            .filter(|f| f.start_ns <= now_ns && now_ns < f.end_ns)
            .filter(|f| air.phy.is_none() || air.rx_power(f.source, node, f.start_ns).is_some())
            .min_by_key(|f| (f.start_ns, f.seq))
            .map(|f| (f.start_ns, f.end_ns))
    }

    /// Whether a receiver has acquired an SFD in a frame currently on air.
    /// Sensitivity and capture apply through the SFD, independently of CCA;
    /// later interference can corrupt the frame but does not erase its SFD.
    /// Delimiters received while another frame is acquired are ignored.
    /// Simultaneous delimiters are considered in source ID order. Reception
    /// must continue through the observation time. Early address rejection
    /// is not modelled here.
    pub fn detects_sfd(&self, node: usize, channel: u32, now_ns: u64) -> bool {
        let Ok(mut air) = self.inner.lock() else {
            return false;
        };
        air.resolve_due(now_ns);
        let observed_end = now_ns.saturating_add(1);
        air.observed_ns = air.observed_ns.max(observed_end);
        let mut observed_start = air
            .frames
            .iter()
            .filter_map(|pending| {
                let f = &pending.frame;
                (!pending.cancelled
                    && f.source != node
                    && f.channel == channel
                    && f.start_ns.saturating_add(SFD_NS) <= now_ns
                    && now_ns < f.end_ns)
                    .then_some(f.start_ns)
            })
            .min();
        // A completed frame can still have blocked an active frame's SFD.
        // Include its entire overlap chain in the observation dependencies.
        while let Some(start) = observed_start {
            let earlier = air
                .frames
                .iter()
                .filter_map(|pending| {
                    let f = &pending.frame;
                    (!pending.cancelled
                        && f.source != node
                        && f.channel == channel
                        && f.start_ns < start
                        && f.end_ns > start)
                        .then_some(f.start_ns)
                })
                .min();
            match earlier {
                Some(start) => observed_start = Some(start),
                None => break,
            }
        }
        air.observe(
            node,
            channel,
            observed_start.unwrap_or(now_ns),
            observed_end,
            observed_start.is_some(),
        );
        if node >= air.nodes.len() {
            return false;
        }
        air.acquisition(node, channel, now_ns, None)
    }

    /// A receiver that stops listening at `now_ns` cannot complete frames
    /// that end later. Mark those frames observed for `node` so that they do
    /// not wait for a sleeping radio. Call it after the final
    /// [`Self::take_received`] at `now_ns`. Returns the abandoned count.
    pub fn abandon_unfinished(&self, node: usize, now_ns: u64) -> usize {
        let Ok(mut air) = self.inner.lock() else {
            return 0;
        };
        air.resolve_due(now_ns);
        air.frames
            .iter_mut()
            .filter(|pending| pending.frame.end_ns > now_ns && pending.unseen_by(node))
            .map(|pending| pending.mark_seen(node))
            .filter(|&marked| marked)
            .count()
    }

    /// CCA mode 1 over `[from_ns, to_ns)` at `node`: busy when a frame from
    /// another radio on `channel` overlaps the window or, in link-budget
    /// mode, when the summed energy of the frames on the air at the same
    /// instant reaches the radio's CCA threshold. Frames that do not overlap
    /// each other are not summed. A radio without a [`RadioPhy`] detects
    /// nothing. Call it once the window has ended, so every frame that
    /// starts inside the window is already on the air.
    pub fn cca_busy(&self, node: usize, channel: u32, from_ns: u64, to_ns: u64) -> bool {
        self.inner.lock().is_ok_and(|mut air| {
            air.resolve_due(to_ns);
            air.observed_ns = air.observed_ns.max(to_ns);
            air.observe(node, channel, from_ns, to_ns, false);
            air.energy_busy(node, channel, from_ns, to_ns)
        })
    }

    /// Calibrated level at time zero of one directed link in dBm; `None` in ideal air
    /// (radios keep their fixed ideal RSSI) or for a disconnected link.
    /// The wider return type preserves the full transmit-power minus loss range.
    pub fn link_rx_power_dbm(&self, source: usize, receiver: usize) -> Option<i32> {
        self.link_rx_power_dbm_at(source, receiver, 0)
    }

    /// Power for a frame starting at the specified virtual time.
    pub fn link_rx_power_dbm_at(&self, source: usize, receiver: usize, at_ns: u64) -> Option<i32> {
        self.inner.lock().ok()?.rx_power(source, receiver, at_ns)
    }

    /// Total in-band energy at `receiver` at `now_ns`, in dBm, from every
    /// other transmitter on `channel`. Link-budget mode only; `None` means
    /// no modelled energy (the radio reports its own noise floor).
    pub fn on_air_rssi_dbm(&self, receiver: usize, channel: u32, now_ns: u64) -> Option<i32> {
        let mut air = self.inner.lock().ok()?;
        air.phy.as_ref()?;
        air.resolve_due(now_ns);
        air.observed_ns = air.observed_ns.max(now_ns.saturating_add(1));
        air.observe(receiver, channel, now_ns, now_ns.saturating_add(1), false);
        let powers: Vec<i32> = air
            .frames
            .iter()
            .filter(|p| !p.cancelled)
            .map(|p| &p.frame)
            .filter(|f| {
                f.source != receiver
                    && f.channel == channel
                    && f.start_ns <= now_ns
                    && now_ns < f.end_ns
            })
            .filter_map(|f| air.rx_power(f.source, receiver, f.start_ns))
            .collect();
        let reference = *powers.iter().max()?;
        let relative_power: f64 = powers
            .iter()
            .map(|&p| libm::pow(10.0, (f64::from(p) - f64::from(reference)) / 10.0))
            .sum();
        Some(libm::round(f64::from(reference) + 10.0 * libm::log10(relative_power)) as i32)
    }

    /// Number of bounded air-buffer evictions while at least one endpoint
    /// had not consumed the frame, another retained frame overlaps it, or a
    /// retained ACK request needs it, plus undecided ACK requests dropped
    /// beyond the same depth. A nonzero
    /// value is a fidelity warning, not a modeled RF loss. Callers must not
    /// use it as packet-loss evidence.
    pub fn pending_evictions(&self) -> u64 {
        self.inner
            .lock()
            .map(|air| air.pending_evictions)
            .unwrap_or_default()
    }

    /// The most recent frames, oldest first (inspection / tests).
    pub fn trace_snapshot(&self) -> Vec<AirFrame> {
        self.inner
            .lock()
            .map(|a| a.history.iter().cloned().collect())
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with_fcs(mut body: Vec<u8>) -> Vec<u8> {
        let c = fcs(&body);
        body.extend_from_slice(&c.to_le_bytes());
        body
    }

    fn node(ext: [u8; 8]) -> RxFilter {
        RxFilter {
            listening: true,
            channel: 0x0B,
            frame_filter: true,
            max_frame_version: 1,
            fcf_reserved_mask: 0,
            accept_types: 0x0F,
            autoack: true,
            pan_id: 0xABCD,
            short_addr: 0xFFFF,
            ext_addr: ext,
            ..Default::default()
        }
    }

    /// Data frame, PAN-ID compressed, extended dst and src, AR set.
    fn unicast(dst: [u8; 8], src: [u8; 8], seq: u8, ar: bool) -> Vec<u8> {
        let mut fcf: u16 = 0x0001 | (1 << 6) | (3 << 10) | (1 << 12) | (3 << 14);
        if ar {
            fcf |= 1 << 5;
        }
        let mut b = fcf.to_le_bytes().to_vec();
        b.push(seq);
        b.extend_from_slice(&0xABCDu16.to_le_bytes());
        b.extend_from_slice(&dst);
        b.extend_from_slice(&src);
        b.extend_from_slice(b"payload");
        with_fcs(b)
    }

    #[test]
    fn fcs_matches_the_802_15_4_check_value() {
        // CRC-16/KERMIT check value over "123456789".
        assert_eq!(fcs(b"123456789"), 0x2189);
    }

    #[test]
    fn filter_accepts_own_ext_address_and_broadcast_and_acks_only_unicast() {
        let me = [1, 0, 0, 0, 0, 0, 0, 0];
        let other = [2, 0, 0, 0, 0, 0, 0, 0];
        let f = node(me);
        let v = filter(&f, &unicast(me, other, 7, true));
        assert!(v.accepted && v.ack);
        let v = filter(&f, &unicast(other, me, 7, true));
        assert!(!v.accepted && !v.ack, "someone else's frame");
        // Broadcast: short dst 0xFFFF, src extended, no AR.
        let fcf: u16 = 0x0001 | (1 << 6) | (2 << 10) | (1 << 12) | (3 << 14);
        let mut b = fcf.to_le_bytes().to_vec();
        b.push(9);
        b.extend_from_slice(&0xABCDu16.to_le_bytes());
        b.extend_from_slice(&0xFFFFu16.to_le_bytes());
        b.extend_from_slice(&other);
        b.extend_from_slice(b"dio");
        let v = filter(&f, &with_fcs(b));
        assert!(v.accepted && !v.ack);
        // A corrupted FCS is still accepted into the FIFO but not acked.
        let mut bad = unicast(me, other, 7, true);
        let n = bad.len();
        bad[n - 1] ^= 0xFF;
        let v = filter(&f, &bad);
        assert!(v.accepted && !v.ack);
        // Wrong PAN.
        let mut g = f.clone();
        g.pan_id = 0x1234;
        assert!(!filter(&g, &unicast(me, other, 7, true)).accepted);
        // ACK frames: length 5, accepted while ACCEPT_FT_2_ACK is set.
        let ack = with_fcs(vec![0x02, 0x00, 7]);
        assert!(filter(&f, &ack).accepted);
        g = f.clone();
        g.accept_types &= !(1 << 2);
        assert!(!filter(&g, &ack).accepted);
        // Filter disabled: everything, and no AUTOACK.
        g = f.clone();
        g.frame_filter = false;
        let v = filter(&g, &unicast(other, me, 7, true));
        assert!(v.accepted && !v.ack);
    }

    #[test]
    fn frames_broadcast_on_time_and_the_addressee_acks_192us_after() {
        let air = Ieee802154AirBus::new();
        let a = air.register().unwrap();
        let b = air.register().unwrap();
        let c = air.register().unwrap();
        let ext = |i: u8| [i, 0, 0, 0, 0, 0, 0, 0];
        air.set_filter(a, &node(ext(1)));
        air.set_filter(b, &node(ext(2)));
        air.set_filter(c, &node(ext(3)));
        let mpdu = unicast(ext(2), ext(1), 42, true);
        let end = air.transmit(a, 0x0B, mpdu.clone(), 1_000_000);
        assert_eq!(end, 1_000_000 + airtime_ns(mpdu.len()));
        // Not received before its last bit.
        assert!(air.take_received(b, 0, end - 1).is_empty());
        assert_eq!(air.on_air(b, 0x0B, end - 1), Some((1_000_000, end)));
        assert_eq!(air.on_air(a, 0x0B, end - 1), None, "own frame");
        assert_eq!(air.on_air(b, 0x0C, end - 1), None, "other channel");
        let rx = air.take_received(b, 0, end);
        assert_eq!(rx.len(), 1);
        assert_eq!(rx[0].mpdu, mpdu);
        assert!(air.take_received(b, 0, end).is_empty(), "delivered once");
        // c hears the data frame too, then b's ACK.
        let ack_end = end + TURNAROUND_NS + airtime_ns(5);
        let rx = air.take_received(c, 0, ack_end);
        assert_eq!(rx.len(), 2);
        assert_eq!(rx[1].source, b);
        // The sender gets exactly the ACK, from b, on time.
        let rx = air.take_received(a, 0, ack_end);
        assert_eq!(rx.len(), 1);
        assert_eq!(rx[0].mpdu, with_fcs(vec![0x02, 0x00, 42]));
        assert_eq!(rx[0].start_ns, end + TURNAROUND_NS);
    }

    #[test]
    fn a_radio_not_listening_at_the_first_bit_misses_the_frame() {
        let air = Ieee802154AirBus::new();
        let a = air.register().unwrap();
        let b = air.register().unwrap();
        let end = air.transmit(a, 0x0B, with_fcs(vec![0x02, 0, 1]), 100);
        assert!(air.take_received(b, 101, end).is_empty());
        assert!(
            air.take_received(b, 0, end).is_empty(),
            "consumed, not re-delivered"
        );
    }

    #[test]
    fn no_ack_from_a_radio_that_is_off_or_on_another_channel() {
        let air = Ieee802154AirBus::new();
        let a = air.register().unwrap();
        let b = air.register().unwrap();
        let ext = |i: u8| [i, 0, 0, 0, 0, 0, 0, 0];
        let mut fb = node(ext(2));
        fb.listening = false;
        air.set_filter(b, &fb);
        let end = air.transmit(a, 0x0B, unicast(ext(2), ext(1), 1, true), 0);
        assert!(air.take_received(a, 0, end + 10_000_000).is_empty());
        fb.listening = true;
        fb.channel = 0x10;
        air.set_filter(b, &fb);
        let end = air.transmit(a, 0x0B, unicast(ext(2), ext(1), 2, true), end);
        assert!(air.take_received(a, 0, end + 10_000_000).is_empty());
    }

    #[test]
    fn sixty_thousand_endpoints_receive_once_and_high_ids_do_not_alias() {
        let air = Ieee802154AirBus::new();
        let count = 60_025;
        for i in 0..count {
            assert_eq!(air.register(), Some(i));
        }
        let source = count - 1;
        let body = with_fcs(vec![0x02, 0, 7]);
        let end = air.transmit(source, 0x0B, body.clone(), 100);
        assert!(air.take_received(source, 0, end).is_empty());
        assert!(air.take_received(64, 0, end - 1).is_empty());
        let mut deliveries = 0;
        for i in 0..source {
            let rx = air.take_received(i, 0, end);
            assert_eq!(rx.len(), 1, "endpoint {i}");
            assert_eq!(rx[0].mpdu, body);
            deliveries += rx.len();
            assert!(air.take_received(i, 0, end).is_empty(), "duplicate {i}");
        }
        assert_eq!(deliveries, count - 1);
        assert!(air.inner.lock().unwrap().frames.is_empty());
        assert_eq!(air.pending_evictions(), 0);
        for i in count..MAX_NODES {
            assert_eq!(air.register(), Some(i));
        }
        assert_eq!(air.register(), None);
        assert!(air.take_received(MAX_NODES, 0, end).is_empty());
    }

    #[test]
    fn late_registration_and_out_of_order_end_times_preserve_delivery() {
        let air = Ieee802154AirBus::new();
        let a = air.register().unwrap();
        for _ in 1..64 {
            air.register().unwrap();
        }
        let end = air.transmit(a, 0x0B, vec![0; 50], 10);
        let b = air.register().unwrap();
        assert_eq!(b, 64);
        let short_end = air.transmit(a, 0x0B, with_fcs(vec![2, 0, 1]), 20);
        assert!(short_end < end);
        let short = air.take_received(b, 0, short_end);
        assert_eq!(short.len(), 1);
        assert_eq!(short[0].seq, 1);
        let long = air.take_received(b, 0, end);
        assert_eq!(long.len(), 1);
        assert_eq!(long[0].seq, 0);
    }

    #[test]
    fn high_endpoint_ack_index_tracks_channel_and_filter_changes() {
        let air = Ieee802154AirBus::new();
        for _ in 0..130 {
            air.register().unwrap();
        }
        let src = [1, 0, 0, 0, 0, 0, 0, 0];
        let dst = [2, 0, 0, 0, 0, 0, 0, 0];
        let sender = 64;
        let receiver = 129;
        let mut f = node(dst);
        air.set_filter(receiver, &f);
        let mut end = air.transmit(sender, 0x0B, unicast(dst, src, 8, true), 0);
        let ack_end = end + TURNAROUND_NS + airtime_ns(5);
        let ack = air.take_received(sender, 0, ack_end);
        assert_eq!(ack.len(), 1);
        assert_eq!(ack[0].source, receiver);
        f.channel = 0x0C;
        air.set_filter(receiver, &f);
        end = air.transmit(sender, 0x0B, unicast(dst, src, 9, true), ack_end);
        assert!(air.take_received(sender, 0, end + 1_000_000).is_empty());
        f.channel = 0x0B;
        f.autoack = false;
        air.set_filter(receiver, &f);
        end = air.transmit(sender, 0x0B, unicast(dst, src, 10, true), end + 1_000_000);
        assert!(air.take_received(sender, 0, end + 1_000_000).is_empty());
    }

    #[test]
    fn snapshot_reclaims_at_shortened_and_out_of_order_end_times() {
        let air = Ieee802154AirBus::with_listening_snapshot();
        let id = air.register().unwrap();
        let long = air.transmit(id, 11, vec![0; 100], 0);
        let (short, seq) = air.transmit_tracked(id, 11, vec![0; 10], 100);
        assert!(short < long);
        air.abort_transmission(seq.unwrap(), 200);
        air.set_progress_watermark(199);
        assert_eq!(air.inner.lock().unwrap().frames.len(), 2);
        air.set_progress_watermark(200);
        assert_eq!(air.inner.lock().unwrap().frames.len(), 1);
        air.set_progress_watermark(long);
        assert!(air.inner.lock().unwrap().frames.is_empty());
    }

    #[test]
    fn snapshot_burst_retains_data_and_ack_capacity_then_reports_overflow() {
        let air = Ieee802154AirBus::with_snapshot_burst(150);
        let id = air.register().unwrap();
        for _ in 0..300 {
            air.transmit(id, 11, with_fcs(vec![2, 0, 0]), 0);
        }
        assert_eq!(air.pending_evictions(), 0);
        air.transmit(id, 11, with_fcs(vec![2, 0, 0]), 0);
        assert_eq!(air.pending_evictions(), 1);
    }

    #[test]
    fn pending_buffer_evictions_are_reported_not_silent() {
        let air = Ieee802154AirBus::new();
        let a = air.register().unwrap();
        let b = air.register().unwrap();
        for i in 0..=AIR_DEPTH {
            air.transmit(a, 0x0B, with_fcs(vec![2, 0, 0]), i as u64 * 1_000_000);
        }
        assert_eq!(air.pending_evictions(), 1);
        let rx = air.take_received(b, 0, u64::MAX);
        assert_eq!(rx.len(), AIR_DEPTH);
        assert_eq!(rx[0].seq, 1);
        air.transmit(MAX_NODES, 0x0B, vec![0], 0);
        assert_eq!(air.trace_snapshot().last().unwrap().seq, AIR_DEPTH as u64);
    }

    #[test]
    fn declared_interference_suppresses_data_and_ack_then_recovers() {
        let air = Ieee802154AirBus::new();
        let a = air.register().unwrap();
        let b = air.register().unwrap();
        let ext = |i: u8| [i, 0, 0, 0, 0, 0, 0, 0];
        air.set_filter(a, &node(ext(1)));
        air.set_filter(b, &node(ext(2)));
        let data = unicast(ext(2), ext(1), 42, true);
        let duration = airtime_ns(data.len());
        let retry_start = 5_000_000;
        let ack_fault_start = retry_start + duration + TURNAROUND_NS;
        // Out-of-order insertion; adjacent windows allowed, overlaps rejected.
        air.add_interference_window(11, ack_fault_start, ack_fault_start + 1)
            .unwrap();
        air.add_interference_window(11, 1_000_001, 2_000_000)
            .unwrap();
        assert!(air
            .add_interference_window(11, 1_500_000, 2_500_000)
            .is_err());
        assert!(air.add_interference_window(128, 0, 1).is_err());
        assert!(air.add_interference_window(11, 3, 3).is_err());
        // Data starts before the fault but overlaps it.
        let end = air.transmit(a, 11, data.clone(), 1_000_000);
        assert!(air.on_air(b, 11, end - 1).is_some());
        assert!(air.take_received(b, 0, end).is_empty());
        assert!(air.take_received(a, 0, end + 1_000_000).is_empty());
        assert_eq!(air.trace_snapshot().len(), 1);
        assert!(air.trace_snapshot()[0].dropped_by_interference);
        assert_eq!(air.interference_drops(), 1);
        assert!(air
            .add_interference_window(11, 20_000_000, 21_000_000)
            .is_err());
        // Next attempt delivers data, but its ACK independently hits a fault.
        let end = air.transmit(a, 11, data.clone(), retry_start);
        assert_eq!(air.take_received(b, 0, end).len(), 1);
        assert!(air.take_received(a, 0, end + 1_000_000).is_empty());
        assert_eq!(air.interference_drops(), 2);
        // Same protocol succeeds after the blackout.
        let end = air.transmit(a, 11, data, 10_000_000);
        assert_eq!(air.take_received(b, 0, end).len(), 1);
        let received = air.take_received(a, 0, end + 1_000_000);
        assert_eq!(received.len(), 1);
        assert_eq!(received[0].mpdu, with_fcs(vec![2, 0, 42]));
        assert_eq!(air.interference_drops(), 2);
        assert_eq!(air.pending_evictions(), 0);
    }

    #[test]
    fn interference_is_channel_specific_and_half_open() {
        let air = Ieee802154AirBus::new();
        let a = air.register().unwrap();
        let b = air.register().unwrap();
        let data = with_fcs(vec![2, 0, 1]);
        let duration = airtime_ns(data.len());
        air.add_interference_window(11, duration, duration * 2)
            .unwrap();
        air.transmit(a, 11, data.clone(), 0);
        air.transmit(a, 12, data.clone(), duration);
        air.transmit(a, 11, data, duration * 2);
        assert_eq!(air.take_received(b, 0, duration * 3).len(), 3);
        assert_eq!(air.interference_drops(), 0);
    }

    /// Ten hours of actual MAC frames through the production medium, with
    /// independent synthetic radio cells. A test driver, not a second engine.
    #[test]
    fn oversized_mpdu_is_not_filtered_or_acknowledged() {
        let f = node([1; 8]);
        let mut bytes = unicast([1; 8], [2; 8], 7, true);
        bytes.truncate(bytes.len() - 2);
        bytes.resize(126, 0);
        let v = filter(&f, &with_fcs(bytes));
        assert!(!v.accepted && !v.ack);
    }

    #[test]
    fn broadcast_address_is_never_autoacknowledged_even_with_ack_request() {
        let f = node([1; 8]);
        let fcf: u16 = 0x0001 | (1 << 5) | (1 << 6) | (2 << 10) | (1 << 12) | (3 << 14);
        let mut b = fcf.to_le_bytes().to_vec();
        b.push(9);
        b.extend_from_slice(&0xABCDu16.to_le_bytes());
        b.extend_from_slice(&0xFFFFu16.to_le_bytes());
        b.extend_from_slice(&[2; 8]);
        b.extend_from_slice(b"broadcast");
        let v = filter(&f, &with_fcs(b));
        assert!(v.accepted);
        assert!(!v.ack);
    }

    #[test]
    fn listening_snapshot_delivers_only_to_original_channel_audience_once() {
        let air = Ieee802154AirBus::with_listening_snapshot();
        let sender = air.register().unwrap();
        let first = air.register().unwrap();
        let second = air.register().unwrap();
        let sleeper = air.register().unwrap();
        let other_channel = air.register().unwrap();
        let mut f = node([1; 8]);
        f.autoack = false;
        air.set_filter(first, &f);
        air.set_filter(second, &f);
        f.channel = 12;
        air.set_filter(other_channel, &f);
        let end = air.transmit(sender, 11, unicast([1; 8], [2; 8], 7, false), 0);
        // Waking, changing channel, or registering after TX does not add an audience member.
        f.channel = 11;
        air.set_filter(sleeper, &f);
        air.set_filter(other_channel, &f);
        let late = air.register().unwrap();
        air.set_filter(late, &f);
        assert!(air.take_received(first, 0, end - 1).is_empty());
        assert_eq!(air.take_received(first, 0, end).len(), 1);
        assert!(air.take_received(first, 0, end).is_empty());
        for id in [sender, sleeper, other_channel, late] {
            assert!(air.take_received(id, 0, end).is_empty());
        }
        assert_eq!(air.take_received(second, 0, end).len(), 1);
        assert!(air.take_received(second, 0, end).is_empty());
        assert_eq!(air.pending_evictions(), 0);
    }

    #[test]
    fn speculative_ack_push_does_not_reclaim_an_earlier_active_frame() {
        let air = Ieee802154AirBus::with_listening_snapshot();
        let a = air.register().unwrap();
        let b = air.register().unwrap();
        let early_end = air.transmit(a, 11, with_fcs(vec![2, 0, 9]), 0);
        air.set_filter(b, &node([1; 8]));
        air.transmit(a, 11, unicast([1; 8], [2; 8], 7, true), 100_000);
        assert_eq!(air.on_air(b, 11, 200_000), Some((0, early_end)));
    }

    #[test]
    fn listening_snapshot_retains_energy_and_counts_only_unobserved_audience_evictions() {
        let air = Ieee802154AirBus::with_listening_snapshot();
        let sender = air.register().unwrap();
        let sleeper = air.register().unwrap();
        let data = unicast([1; 8], [2; 8], 7, false);
        let end = air.transmit(sender, 11, data.clone(), 0);
        assert!(air.take_received(sleeper, 0, end - 1).is_empty());
        assert_eq!(air.on_air(sleeper, 11, end - 1), Some((0, end)));
        assert!(air.take_received(sleeper, 0, end).is_empty());
        assert_eq!(air.on_air(sleeper, 11, end), None);
        // Sleeping endpoints do not force completed frames to stay pending.
        for i in 1..=300 {
            air.transmit(sender, 11, data.clone(), i * 10_000_000);
        }
        assert_eq!(air.pending_evictions(), 0);
        let mut f = node([1; 8]);
        f.autoack = false;
        air.set_filter(sleeper, &f);
        for i in 301..=600 {
            air.transmit(sender, 11, data.clone(), i * 10_000_000);
        }
        assert_eq!(
            air.pending_evictions(),
            44,
            "only the 300 unconsumed eligible frames count"
        );
    }

    #[test]
    fn ten_hour_connectivity_replay_quantifies_retry_tradeoff() {
        const SECOND: u64 = 1_000_000_000;
        const ROUTERS: usize = 25;
        const SENSORS: usize = 4;
        const ROUNDS: usize = 120;

        // (delivered unique samples, physical attempts, interference drops, retry recoveries)
        fn run(retry: bool) -> (usize, usize, u64, usize) {
            let mut delivered = 0;
            let mut attempts = 0;
            let mut drops = 0;
            let mut recovered = 0;
            let address = |i: usize| [(i + 1) as u8, 0, 0, 0, 0, 0, 0, 0];
            for cell in 0..ROUTERS {
                let air = Ieee802154AirBus::new();
                for id in 0..=SENSORS {
                    assert_eq!(air.register(), Some(id));
                    air.set_filter(id, &node(address(id)));
                }
                // Five of 25 independent cells lose their radio channel for one hour.
                if cell < 5 {
                    air.add_interference_window(11, 7200 * SECOND, 10800 * SECOND)
                        .unwrap();
                }
                let mut events = BTreeSet::new();
                for round in 0..ROUNDS {
                    for sensor in 1..=SENSORS {
                        let time = round as u64 * 300 * SECOND + sensor as u64 * 10_000_000;
                        events.insert((time, sensor, round as u8, false));
                    }
                }
                while let Some((time, sensor, seq, is_retry)) = events.pop_first() {
                    let packet = unicast(address(0), address(sensor), seq, true);
                    let end = air.transmit(sensor, 11, packet.clone(), time);
                    let now = end + TURNAROUND_NS + airtime_ns(5);
                    let at_router = air.take_received(0, 0, now);
                    let at_sender = air.take_received(sensor, 0, now);
                    attempts += 1;
                    if at_router.is_empty() {
                        assert!(at_sender.is_empty(), "blocked data must not get an ACK");
                        if retry && !is_retry {
                            events.insert((time + 3601 * SECOND, sensor, seq, true));
                        }
                    } else {
                        assert_eq!(at_router.len(), 1);
                        assert_eq!(at_router[0].mpdu, packet);
                        assert_eq!(at_sender.len(), 1);
                        assert_eq!(at_sender[0].mpdu, with_fcs(vec![2, 0, seq]));
                        delivered += 1;
                        recovered += usize::from(is_retry);
                    }
                    // Other radios hear the traffic but do not participate in this flow.
                    // Drain their observations, so buffer eviction cannot masquerade as RF loss.
                    for id in 1..=SENSORS {
                        if id != sensor {
                            air.take_received(id, 0, now);
                        }
                    }
                    // A real scheduler declares progress at each deadline; without
                    // it the air must retain every ACK decision for revision and
                    // reports the evictions as a fidelity warning.
                    air.set_progress_watermark(now);
                }
                assert_eq!(air.pending_evictions(), 0);
                drops += air.interference_drops();
            }
            (delivered, attempts, drops, recovered)
        }

        let no_retry = run(false);
        let delayed_retry = run(true);
        assert_eq!(no_retry, (11_760, 12_000, 240, 0));
        assert_eq!(delayed_retry, (12_000, 12_240, 240, 240));
        assert_eq!(run(true), delayed_retry, "deterministic replay");
        println!(
            "10h / 100 sensors / 25 independent cells: no retry {no_retry:?}; one delayed retry {delayed_retry:?} (delivered, attempts, interference drops, recovered)"
        );
    }

    /// Illustrative RF values only. No CC2538 board or site measurements were used.
    fn set_test_radio_phy(air: &Ieee802154AirBus, ids: &[usize]) {
        for &id in ids {
            air.set_radio_phy(
                id,
                RadioPhy {
                    tx_power_dbm: 0,
                    sensitivity_dbm: -100,
                    cca_threshold_dbm: -85,
                },
            )
            .unwrap();
        }
    }

    fn ext(id: u8) -> [u8; 8] {
        [id, 0, 0, 0, 0, 0, 0, 0]
    }

    #[test]
    fn rf_configuration_cannot_rewrite_in_flight_or_decided_frames() {
        let air = Ieee802154AirBus::with_link_budget(6.0);
        let (a, b) = (air.register().unwrap(), air.register().unwrap());
        let c = air.register().unwrap();
        air.set_filter(a, &node(ext(1)));
        air.set_filter(b, &node(ext(2)));
        let spec = RadioPhy {
            tx_power_dbm: 0,
            sensitivity_dbm: -100,
            cca_threshold_dbm: -85,
        };
        air.set_radio_phy(a, spec).unwrap();
        air.set_radio_phy(b, spec).unwrap();
        air.set_radio_phy(c, spec).unwrap();
        air.set_radio_group(a, 1).unwrap();
        air.set_radio_group(b, 2).unwrap();
        air.set_radio_group(c, 2).unwrap();
        air.set_group_path_loss(1, 2, 75).unwrap();
        air.set_group_path_loss(1, 2, 70).unwrap();
        air.set_path_loss(a, b, 60).unwrap();
        air.set_path_loss(b, a, 60).unwrap();

        let end = air.transmit(a, 0x0B, unicast(ext(2), ext(1), 1, true), 1_000);
        assert_eq!(air.on_air_rssi_dbm(b, 0x0B, end - 1), Some(-60));
        let changed_spec = RadioPhy {
            tx_power_dbm: -50,
            ..spec
        };
        assert!(air.set_radio_phy(a, changed_spec).is_err());
        assert!(air.set_radio_group(b, 3).is_err());
        assert!(air.set_group_path_loss(1, 2, 120).is_err());
        assert!(air.set_group_path_loss(2, 1, 120).is_err());
        assert!(air.set_path_loss(a, b, 120).is_err());
        assert!(air.set_path_loss(a, c, 120).is_err());
        assert!(air.enable_link_budget(1.0).is_err());
        assert_eq!(air.link_rx_power_dbm(a, b), Some(-60));
        assert_eq!(air.link_rx_power_dbm(a, c), Some(-70));
        assert_eq!(air.take_received(b, 0, end).len(), 1);

        let ack_end = end + TURNAROUND_NS + airtime_ns(5);
        assert_eq!(air.take_received(a, 0, ack_end).len(), 1);
        assert!(air.set_path_loss(b, a, 120).is_err());
        assert!(air.set_radio_phy(b, changed_spec).is_err());
        assert_eq!(air.link_rx_power_dbm(b, a), Some(-60));

        // Idempotent writes and cloned handles use the same frozen state.
        let clone = air.clone();
        clone.set_radio_phy(a, spec).unwrap();
        clone.set_radio_group(a, 1).unwrap();
        clone.set_group_path_loss(1, 2, 70).unwrap();
        clone.set_path_loss(a, b, 60).unwrap();
        let late = clone.register().unwrap();
        assert!(clone.set_radio_phy(late, spec).is_err());
        assert!(clone.set_path_loss(a, late, 60).is_err());
        assert_eq!(air.late_publications(), 0);
    }

    #[test]
    fn rf_configuration_freezes_on_transmit_without_an_observation() {
        let air = Ieee802154AirBus::with_link_budget(6.0);
        let (a, b) = (air.register().unwrap(), air.register().unwrap());
        set_test_radio_phy(&air, &[a, b]);
        air.set_path_loss(a, b, 60).unwrap();
        let end = air.transmit(a, 0x0B, unicast(ext(2), ext(1), 1, false), 0);
        assert!(air.set_path_loss(a, b, 120).is_err());
        assert_eq!(air.take_received(b, 0, end).len(), 1);
    }

    /// Only explicit, directed, calibrated RF links are audible.
    #[test]
    fn path_loss_window_samples_data_and_ack_separately() {
        let air = Ieee802154AirBus::with_link_budget(6.0);
        let a = air.register().unwrap();
        let b = air.register().unwrap();
        air.set_filter(a, &node(ext(1)));
        air.set_filter(b, &node(ext(2)));
        set_test_radio_phy(&air, &[a, b]);
        air.set_path_loss(a, b, 70).unwrap();
        air.set_path_loss(b, a, 70).unwrap();
        let frame = unicast(ext(2), ext(1), 8, true);
        let start = 1_000_000;
        let ack = start + airtime_ns(frame.len()) + TURNAROUND_NS;
        for (src, dst) in [(a, b), (b, a)] {
            air.set_path_loss_window(src, dst, start + 1..ack + 1, 110)
                .unwrap();
        }
        air.transmit(a, 11, frame, start);
        assert!(air.set_path_loss_window(a, b, 1..2, 10).is_err());
        assert_eq!(air.on_air_rssi_dbm(b, 11, start + 2), Some(-70));
        assert_eq!(air.take_received(b, 0, ack).len(), 1);
        assert_eq!(air.on_air_rssi_dbm(a, 11, ack + 1), Some(-110));
        assert!(air.take_received(a, 0, ack + airtime_ns(5)).is_empty());
        assert_eq!(air.link_rx_power_dbm_at(b, a, ack + 1), Some(-70));
    }

    #[test]
    fn physical_link_respects_receive_sensitivity_and_cca() {
        let air = Ieee802154AirBus::with_link_budget(6.0);
        let a = air.register().unwrap();
        let b = air.register().unwrap();
        let c = air.register().unwrap();
        air.set_filter(a, &node(ext(1)));
        air.set_filter(b, &node(ext(2)));
        air.set_filter(c, &node(ext(3)));
        set_test_radio_phy(&air, &[a, b, c]);
        air.set_path_loss(a, b, 70).unwrap();
        air.set_path_loss(b, a, 70).unwrap();
        // c is not connected, even though its channel matches.
        let tx = unicast(ext(2), ext(1), 8, true);
        let end = air.transmit(a, 0x0B, tx.clone(), 1_000_000);
        assert_eq!(air.on_air(b, 0x0B, end - 1), Some((1_000_000, end)));
        assert_eq!(air.on_air_rssi_dbm(b, 0x0B, end - 1), Some(-70));
        assert!(air.on_air(c, 0x0B, end - 1).is_none());
        assert_eq!(air.on_air_rssi_dbm(c, 0x0B, end - 1), None);
        assert!(air.take_received(b, 0, end - 1).is_empty());
        let got = air.take_received(b, 0, end);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].mpdu, tx);
        let ack_end = end + TURNAROUND_NS + airtime_ns(5);
        assert_eq!(air.take_received(a, 0, ack_end).len(), 1);
        assert!(air.take_received(c, 0, ack_end).is_empty());
        // A separate configuration at -110 dBm is below b's sensitivity.
        let air = Ieee802154AirBus::with_link_budget(6.0);
        let (a, b) = (air.register().unwrap(), air.register().unwrap());
        air.set_filter(a, &node(ext(1)));
        air.set_filter(b, &node(ext(2)));
        set_test_radio_phy(&air, &[a, b]);
        air.set_path_loss(a, b, 110).unwrap();
        air.set_path_loss(b, a, 70).unwrap();
        let end2 = air.transmit(
            a,
            0x0B,
            unicast(ext(2), ext(1), 9, true),
            ack_end + 1_000_000,
        );
        assert_eq!(air.on_air(b, 0x0B, end2 - 1), None);
        assert!(air.take_received(b, 0, end2).is_empty());
        assert!(air
            .take_received(a, 0, end2 + TURNAROUND_NS + airtime_ns(5))
            .is_empty());
    }

    #[test]
    fn sfd_acquisition_ignores_later_interference_and_requires_listening_from_start() {
        let air = Ieee802154AirBus::with_link_budget(6.0);
        let (a, b, c, late) = (
            air.register().unwrap(),
            air.register().unwrap(),
            air.register().unwrap(),
            air.register().unwrap(),
        );
        set_test_radio_phy(&air, &[a, b, c, late]);
        for receiver in [b, late] {
            air.set_path_loss(a, receiver, 90).unwrap();
            air.set_path_loss(c, receiver, 90).unwrap();
        }
        air.set_filter(b, &node(ext(2)));
        let mut late_filter = node(ext(4));
        late_filter.listening = false;
        air.set_filter_at(late, &late_filter, 0);
        late_filter.listening = true;
        air.set_filter_at(late, &late_filter, 1);
        let end = air.transmit(a, 0x0B, unicast(ext(2), ext(1), 1, false), 0);
        air.transmit(c, 0x0B, unicast(ext(2), ext(3), 2, false), SFD_NS + 1);
        assert!(air.detects_sfd(b, 0x0B, SFD_NS));
        assert!(!air.detects_sfd(late, 0x0B, SFD_NS));
        assert!(air.detects_sfd(b, 0x0B, SFD_NS + 1));
        assert!(air.take_received(b, 0, end).is_empty());
    }

    #[test]
    fn sfd_capture_window_ends_when_the_delimiter_is_received() {
        for (interferer_start, acquired) in [(SFD_NS - 1, false), (SFD_NS, true)] {
            let air = Ieee802154AirBus::with_link_budget(6.0);
            let (a, b, c) = (
                air.register().unwrap(),
                air.register().unwrap(),
                air.register().unwrap(),
            );
            set_test_radio_phy(&air, &[a, b, c]);
            air.set_path_loss(a, b, 90).unwrap();
            air.set_path_loss(c, b, 90).unwrap();
            air.set_filter(b, &node(ext(2)));
            let end = air.transmit(a, 0x0B, unicast(ext(2), ext(1), 1, false), 0);
            air.transmit(c, 0x0B, unicast(ext(2), ext(3), 2, false), interferer_start);
            // The first poll is after interference started; no cached poll is needed.
            assert_eq!(air.detects_sfd(b, 0x0B, SFD_NS + 1), acquired);
            assert!(air.take_received(b, 0, end).is_empty());
        }
    }

    #[test]
    fn sfd_keeps_the_first_acquisition_across_overlapping_frames() {
        for link_budget in [false, true] {
            for reverse in [false, true] {
                for early_poll in [false, true] {
                    let air = if link_budget {
                        Ieee802154AirBus::with_link_budget(6.0)
                    } else {
                        Ieee802154AirBus::new()
                    };
                    let (a, b, c) = (
                        air.register().unwrap(),
                        air.register().unwrap(),
                        air.register().unwrap(),
                    );
                    air.set_filter(b, &node(ext(2)));
                    if link_budget {
                        set_test_radio_phy(&air, &[a, b, c]);
                        air.set_path_loss(a, b, 90).unwrap();
                        air.set_path_loss(c, b, 80).unwrap();
                    }
                    let first = unicast(ext(2), ext(1), 1, false);
                    let first_end = airtime_ns(first.len());
                    let second_start = SFD_NS + 1;
                    let second = vec![0; 127];
                    let second_end = second_start + airtime_ns(second.len());
                    if reverse {
                        air.transmit(c, 0x0B, second, second_start);
                        air.transmit(a, 0x0B, first, 0);
                    } else {
                        air.transmit(a, 0x0B, first, 0);
                        air.transmit(c, 0x0B, second, second_start);
                    }
                    if early_poll {
                        assert!(air.detects_sfd(b, 0x0B, SFD_NS));
                        assert!(air.detects_sfd(b, 0x0B, first_end - 1));
                        assert!(air.detects_sfd(b, 0x0B, SFD_NS));
                    }
                    // Even consuming the first frame at all endpoints must not
                    // erase the acquisition that blocked the second delimiter.
                    for endpoint in [a, b, c] {
                        air.take_received(endpoint, 0, first_end);
                    }
                    assert!(!air.detects_sfd(b, 0x0B, first_end));
                    assert!(!air.detects_sfd(b, 0x0B, second_end - 1));
                    assert_eq!(air.late_publications(), 0);
                }
            }
        }
    }

    #[test]
    fn blocked_stronger_frame_is_neither_heard_nor_acknowledged() {
        for physical in [false, true] {
            for reverse in [false, true] {
                for poll in [false, true] {
                    let air = if physical {
                        Ieee802154AirBus::with_link_budget(6.0)
                    } else {
                        Ieee802154AirBus::new()
                    };
                    let (a, b, c) = (
                        air.register().unwrap(),
                        air.register().unwrap(),
                        air.register().unwrap(),
                    );
                    air.set_filter(b, &node(ext(2)));
                    if physical {
                        set_test_radio_phy(&air, &[a, b, c]);
                        air.set_path_loss(a, b, 90).unwrap();
                        air.set_path_loss(c, b, 80).unwrap();
                    }
                    let first = unicast(ext(2), ext(1), 1, false);
                    let first_end = airtime_ns(first.len());
                    let mut second = unicast(ext(2), ext(3), 2, true);
                    second.truncate(second.len() - 2);
                    second.extend_from_slice(&[42; 40]);
                    let second = with_fcs(second);
                    let second_start = SFD_NS + 1;
                    let second_end = second_start + airtime_ns(second.len());
                    if reverse {
                        air.transmit(c, 0x0B, second, second_start);
                        air.transmit(a, 0x0B, first, 0);
                    } else {
                        air.transmit(a, 0x0B, first, 0);
                        air.transmit(c, 0x0B, second, second_start);
                    }
                    if poll {
                        assert!(air.detects_sfd(b, 0x0B, SFD_NS));
                    }
                    let first_rx = air.take_received_heard(b, 0, first_end);
                    if !physical {
                        assert_eq!(first_rx.len(), 1);
                        assert!(first_rx[0].1);
                    }
                    assert!(!air.detects_sfd(b, 0x0B, second_end - 1));
                    let second_rx = air.take_received_heard(b, 0, second_end);
                    assert_eq!(second_rx.len(), 1);
                    assert_eq!(second_rx[0].0.source, c);
                    assert!(!second_rx[0].1);
                    air.resolve_acks(second_end + TURNAROUND_NS);
                    assert!(!air.trace_snapshot().iter().any(|f| f.source == b));
                    assert_eq!(air.late_publications(), 0);
                }
            }
        }
    }

    #[test]
    fn reception_and_ack_resume_after_acquisition_is_interrupted() {
        let air = Ieee802154AirBus::new();
        let (a, b, c) = (
            air.register().unwrap(),
            air.register().unwrap(),
            air.register().unwrap(),
        );
        let mut settings = node(ext(2));
        air.set_filter_at(b, &settings, 0);
        air.transmit(a, 0x0B, vec![0; 127], 0);
        settings.listening = false;
        air.set_filter_at(b, &settings, SFD_NS + 1);
        settings.listening = true;
        air.set_filter_at(b, &settings, SFD_NS + 2);
        let end = air.transmit(c, 0x0B, unicast(ext(2), ext(3), 2, true), SFD_NS + 2);
        assert!(air.detects_sfd(b, 0x0B, SFD_NS + 2 + SFD_NS));
        assert!(air
            .take_received_heard(b, 0, end)
            .iter()
            .any(|(frame, heard)| frame.source == c && *heard));
        air.resolve_acks(end + TURNAROUND_NS);
        assert!(air.trace_snapshot().iter().any(|frame| frame.source == b));
    }

    #[test]
    fn late_earlier_acquisition_revises_ideal_autoack() {
        let air = Ieee802154AirBus::new();
        let (a, b, c) = (
            air.register().unwrap(),
            air.register().unwrap(),
            air.register().unwrap(),
        );
        air.set_filter(b, &node(ext(2)));
        let start = SFD_NS + 1;
        let end = air.transmit(c, 0x0B, unicast(ext(2), ext(3), 2, true), start);
        air.resolve_acks(end + TURNAROUND_NS);
        assert!(air.trace_snapshot().iter().any(|f| f.source == b));
        air.transmit(a, 0x0B, unicast(ext(2), ext(1), 1, false), 0);
        assert!(!air.trace_snapshot().iter().any(|f| f.source == b));
    }

    #[test]
    fn completed_ack_requests_do_not_fill_snapshot_frame_queue() {
        let air = Ieee802154AirBus::with_listening_snapshot();
        let (a, b) = (air.register().unwrap(), air.register().unwrap());
        air.set_filter(a, &node(ext(1)));
        air.set_filter(b, &node(ext(2)));
        let mut start = 0;
        for seq in 0..AIR_DEPTH * 3 {
            let end = air.transmit(a, 0x0B, unicast(ext(2), ext(1), seq as u8, true), start);
            assert!(air
                .take_received_heard(b, 0, end)
                .iter()
                .any(|(_, heard)| *heard));
            let ack_end = end + TURNAROUND_NS + airtime_ns(5);
            assert!(air
                .take_received_heard(a, 0, ack_end)
                .iter()
                .any(|(_, heard)| *heard));
            start = ack_end;
            air.set_progress_watermark(start);
        }
        assert_eq!(air.pending_evictions(), 0);
        assert_eq!(air.late_publications(), 0);
        assert!(air.inner.lock().unwrap().frames.len() < 4);
    }

    #[test]
    fn alternating_channels_reclaim_completed_acquisition_chains() {
        for physical in [false, true] {
            for snapshot in [false, true] {
                let air = if snapshot {
                    Ieee802154AirBus::with_listening_snapshot()
                } else {
                    Ieee802154AirBus::new()
                };
                if physical {
                    air.enable_link_budget(6.0).unwrap();
                }
                let (a, b, c) = (
                    air.register().unwrap(),
                    air.register().unwrap(),
                    air.register().unwrap(),
                );
                air.set_filter(b, &node(ext(2)));
                if physical {
                    set_test_radio_phy(&air, &[a, b, c]);
                }
                let duration = airtime_ns(127);
                let step = duration * 3 / 5;
                for i in 0..(AIR_DEPTH * 3) {
                    let now = i as u64 * step;
                    air.set_progress_watermark(now);
                    for endpoint in [a, b, c] {
                        air.take_received(endpoint, 0, now);
                    }
                    air.transmit(
                        if i % 2 == 0 { a } else { c },
                        if i % 2 == 0 { 0x0B } else { 0x0C },
                        vec![0; 127],
                        now,
                    );
                    assert!(air.inner.lock().unwrap().frames.len() < 12);
                }
                assert_eq!(air.pending_evictions(), 0);
                assert_eq!(air.history_evictions(), 0);
                assert_eq!(air.late_publications(), 0);
            }
        }
    }

    #[test]
    fn sfd_can_acquire_a_delimiter_at_the_previous_frames_end() {
        let air = Ieee802154AirBus::new();
        let (a, b, c) = (
            air.register().unwrap(),
            air.register().unwrap(),
            air.register().unwrap(),
        );
        air.set_filter(b, &node(ext(2)));
        let first = unicast(ext(2), ext(1), 1, false);
        let end = air.transmit(a, 0x0B, first, 0);
        let next_end = air.transmit(c, 0x0B, vec![0; 127], end - SFD_NS);
        assert!(air.detects_sfd(b, 0x0B, end - 1));
        assert!(air.detects_sfd(b, 0x0B, end));
        assert!(air.detects_sfd(b, 0x0B, next_end - 1));
        assert!(!air.detects_sfd(b, 0x0B, next_end));
    }

    #[test]
    fn sfd_reacquires_after_listening_was_interrupted() {
        let air = Ieee802154AirBus::new();
        let (a, b, c) = (
            air.register().unwrap(),
            air.register().unwrap(),
            air.register().unwrap(),
        );
        let mut receiver = node(ext(2));
        air.set_filter_at(b, &receiver, 0);
        air.transmit(a, 0x0B, vec![0; 127], 0);
        receiver.listening = false;
        air.set_filter_at(b, &receiver, SFD_NS + 1);
        receiver.listening = true;
        air.set_filter_at(b, &receiver, SFD_NS + 2);
        let second_start = SFD_NS + 2;
        let end = air.transmit(c, 0x0B, vec![0; 127], second_start);
        assert!(air.detects_sfd(b, 0x0B, SFD_NS));
        assert!(!air.detects_sfd(b, 0x0B, SFD_NS + 1));
        assert!(air.detects_sfd(b, 0x0B, second_start + SFD_NS));
        assert!(air.detects_sfd(b, 0x0B, end - 1));
    }

    #[test]
    fn sfd_overlap_history_is_bounded_and_eviction_is_reported() {
        let air = Ieee802154AirBus::new();
        let (a, b) = (air.register().unwrap(), air.register().unwrap());
        air.set_filter(b, &node(ext(2)));
        for i in 0..=AIR_DEPTH {
            air.transmit(a, 0x0B, vec![0; 127], i as u64);
        }
        assert_eq!(air.inner.lock().unwrap().frames.len(), AIR_DEPTH);
        assert_eq!(air.pending_evictions(), 1);
    }

    #[test]
    fn evicting_consumed_sfd_overlap_history_is_reported() {
        let air = Ieee802154AirBus::new();
        let (a, b) = (air.register().unwrap(), air.register().unwrap());
        air.set_filter(b, &node(ext(2)));
        air.transmit(a, 0x0B, vec![0; 127], 0);
        air.transmit(a, 0x0B, vec![0; 127], 1);
        {
            let mut inner = air.inner.lock().unwrap();
            inner.frames[0].mark_seen(b);
        }
        for i in 2..=AIR_DEPTH {
            air.transmit(a, 0x0B, vec![0; 127], i as u64);
        }
        assert_eq!(air.pending_evictions(), 1);
    }

    #[test]
    fn sfd_is_lost_if_reception_stops_after_acquisition() {
        for change in 0..3 {
            let air = Ieee802154AirBus::with_link_budget(6.0);
            let (a, b) = (air.register().unwrap(), air.register().unwrap());
            set_test_radio_phy(&air, &[a, b]);
            air.set_path_loss(a, b, 90).unwrap();
            let mut receiver = node(ext(2));
            air.set_filter_at(b, &receiver, 0);
            let end = air.transmit(a, 0x0B, unicast(ext(2), ext(1), 1, false), 0);
            assert!(air.detects_sfd(b, 0x0B, SFD_NS));
            let change_at = SFD_NS + 1;
            match change {
                0 => {
                    receiver.listening = false;
                    air.set_filter_at(b, &receiver, change_at);
                }
                1 => {
                    receiver.channel = 0x0C;
                    air.set_filter_at(b, &receiver, change_at);
                }
                _ => {
                    air.transmit(b, 0x0C, unicast(ext(1), ext(2), 2, false), change_at);
                }
            }
            assert!(!air.detects_sfd(b, 0x0B, change_at));
            assert!(!air.detects_sfd(b, 0x0B, end - 1));
        }
    }

    #[test]
    fn late_sfd_dependencies_are_reported_with_half_open_windows() {
        // Base time leaves room for a 30-byte frame that ends at the first
        // observed instant.
        let start = 10_000_000;
        let now = start + SFD_NS;
        let setup = || {
            let air = Ieee802154AirBus::with_link_budget(6.0);
            let (a, b) = (air.register().unwrap(), air.register().unwrap());
            set_test_radio_phy(&air, &[a, b]);
            air.set_path_loss(a, b, 90).unwrap();
            air.set_filter_at(b, &node(ext(2)), 0);
            air.transmit(a, 0x0B, unicast(ext(2), ext(1), 1, false), start);
            assert!(air.detects_sfd(b, 0x0B, now));
            (air, a, b)
        };
        for at in [start, now] {
            let (air, _, b) = setup();
            let mut f = node(ext(2));
            f.listening = false;
            air.set_filter_at(b, &f, at);
            assert_eq!(air.late_publications(), 1);
            assert!(!air.detects_sfd(b, 0x0B, now));
        }
        // A previously negative SFD can also change when listening is
        // published retroactively.
        {
            let air = Ieee802154AirBus::new();
            let (a, b) = (air.register().unwrap(), air.register().unwrap());
            let mut f = node(ext(2));
            f.listening = false;
            air.set_filter_at(b, &f, 0);
            air.transmit(a, 0x0B, unicast(ext(2), ext(1), 1, false), start);
            assert!(!air.detects_sfd(b, 0x0B, now));
            f.listening = true;
            air.set_filter_at(b, &f, start);
            assert_eq!(air.late_publications(), 1);
            assert!(air.detects_sfd(b, 0x0B, now));
        }
        for change in 0..3 {
            let (air, _, b) = setup();
            let mut f = node(ext(2));
            match change {
                0 => f.channel = 0x0C,
                1 => f.ack_pending = !f.ack_pending,
                _ => f.listening = false,
            }
            air.set_filter_at(b, &f, if change == 2 { now + 1 } else { start });
            assert_eq!(air.late_publications(), u64::from(change == 0));
            assert_eq!(air.detects_sfd(b, 0x0B, now), change != 0);
        }
        for (channel, tx_start, expected) in [
            (
                0x0C,
                start - airtime_ns(unicast(ext(1), ext(2), 2, false).len()),
                false,
            ),
            (0x0B, start, true),
            (0x0C, now, true),
            (0x0C, now + 1, false),
        ] {
            let (air, _, b) = setup();
            air.transmit(b, channel, unicast(ext(1), ext(2), 2, false), tx_start);
            assert_eq!(air.late_publications(), u64::from(expected));
            assert_eq!(air.detects_sfd(b, 0x0B, now), !expected);
        }
    }

    #[test]
    fn evicted_sfd_settings_remain_conservatively_reported_until_settled() {
        let air = Ieee802154AirBus::new();
        let b = air.register().unwrap();
        let other = air.register().unwrap();
        let mut f = node(ext(2));
        air.set_filter_at(b, &f, 0);
        {
            let mut inner = air.inner.lock().unwrap();
            for i in 0..=MAX_OBSERVATIONS {
                let start = 1_000 + i as u64 * 10;
                inner.observe(if i == 0 { b } else { other }, 0x0B, start, start + 1, true);
            }
            assert_eq!(inner.observations.len(), MAX_OBSERVATIONS);
            assert_eq!(inner.sfd_observations_forgotten, Some((1_000, 1_001)));
        }
        f.listening = false;
        air.set_filter_at(b, &f, 1_000);
        assert_eq!(air.late_publications(), 1);
        air.set_progress_watermark(1_001);
        assert_eq!(air.inner.lock().unwrap().sfd_observations_forgotten, None);
    }

    /// a sends to b on 0x0B; b listens on 0x0B and, if `b_tx` is set,
    /// transmits on that channel during a's frame. Returns (frames b
    /// decoded, ACKs back at a).
    fn half_duplex(b_tx: Option<u32>) -> (usize, usize) {
        let air = Ieee802154AirBus::with_link_budget(6.0);
        let (a, b, c) = (
            air.register().unwrap(),
            air.register().unwrap(),
            air.register().unwrap(),
        );
        for (id, addr) in [(a, 1), (b, 2), (c, 3)] {
            air.set_filter(id, &node(ext(addr)));
        }
        set_test_radio_phy(&air, &[a, b, c]);
        for (from, to) in [(a, b), (b, a)] {
            air.set_path_loss(from, to, 60).unwrap();
        }
        let end = air.transmit(a, 0x0B, unicast(ext(2), ext(1), 5, true), 10_000_000);
        if let Some(channel) = b_tx {
            air.transmit(b, channel, unicast(ext(3), ext(2), 6, false), 10_100_000);
        }
        let got = air.take_received(b, 0, end).len();
        let acks = air
            .take_received(a, 0, end + TURNAROUND_NS + airtime_ns(5))
            .iter()
            .filter(|f| f.mpdu.len() == 5)
            .count();
        (got, acks)
    }

    #[test]
    fn a_transmitting_radio_decodes_nothing_on_any_channel() {
        assert_eq!(half_duplex(None), (1, 1), "control");
        assert_eq!(half_duplex(Some(0x0B)), (0, 0), "same channel");
        assert_eq!(half_duplex(Some(0x0C)), (0, 0), "other channel");
    }

    #[test]
    fn undecided_ack_requests_are_bounded_and_reported() {
        let air = Ieee802154AirBus::new();
        let a = air.register().unwrap();
        let b = air.register().unwrap();
        air.set_filter(b, &node(ext(2)));
        let mut end = 0;
        for i in 0..=AIR_DEPTH {
            end = air.transmit(
                a,
                0x0B,
                unicast(ext(2), ext(1), i as u8, true),
                i as u64 * 10_000_000,
            );
        }
        let inner = air.inner.lock().unwrap();
        assert_eq!(inner.unresolved.len(), AIR_DEPTH);
        // The earliest request is the one dropped.
        assert_eq!(inner.unresolved.keys().next().unwrap().1, 1);
        drop(inner);
        // One data frame and one ACK request beyond the depth.
        assert_eq!(air.pending_evictions(), 2);
        let acks = air.take_received(a, 0, end + TURNAROUND_NS + airtime_ns(5));
        assert_eq!(acks.len(), AIR_DEPTH);
        assert!(acks.iter().all(|f| f.mpdu.len() == 5));
    }

    #[test]
    fn physical_equal_power_overlap_drops_frames_and_retracts_autoack() {
        let air = Ieee802154AirBus::with_link_budget(6.0);
        let (a, b, c) = (
            air.register().unwrap(),
            air.register().unwrap(),
            air.register().unwrap(),
        );
        for (id, addr) in [(a, 1), (b, 2), (c, 3)] {
            air.set_filter(id, &node(ext(addr)));
        }
        set_test_radio_phy(&air, &[a, b, c]);
        for (from, to) in [(a, b), (c, b), (b, a), (b, c)] {
            air.set_path_loss(from, to, 60).unwrap();
        }
        let ea = air.transmit(a, 0x0B, unicast(ext(2), ext(1), 5, true), 10_000_000);
        let ec = air.transmit(c, 0x0B, unicast(ext(2), ext(3), 6, true), 10_000_000);
        assert_eq!(ea, ec);
        assert!(air.take_received(b, 0, ec).is_empty(), "collided data");
        let ack_end = ec + TURNAROUND_NS + airtime_ns(5);
        assert!(
            air.take_received(a, 0, ack_end).is_empty(),
            "no phantom ACK"
        );
        assert!(
            air.take_received(c, 0, ack_end).is_empty(),
            "no phantom ACK"
        );
        assert!(air.trace_snapshot().iter().all(|f| f.mpdu.len() != 5));
        // b loses both frames; each half-duplex sender loses the other one.
        assert_eq!(air.link_drops(), 4);
    }

    #[test]
    fn physical_capture_is_receiver_specific_and_deterministic() {
        let air = Ieee802154AirBus::with_link_budget(6.0);
        let (a, b, c) = (
            air.register().unwrap(),
            air.register().unwrap(),
            air.register().unwrap(),
        );
        for (id, addr) in [(a, 1), (b, 2), (c, 3)] {
            air.set_filter(id, &node(ext(addr)));
        }
        // Desired signal = -50 dBm; interferer = -85 dBm at b.
        set_test_radio_phy(&air, &[a, b, c]);
        air.set_path_loss(a, b, 50).unwrap();
        air.set_path_loss(c, b, 85).unwrap();
        air.set_path_loss(b, a, 50).unwrap();
        let good = unicast(ext(2), ext(1), 5, true);
        let ea = air.transmit(a, 0x0B, good.clone(), 10_000_000);
        let ec = air.transmit(c, 0x0B, unicast(ext(2), ext(3), 6, true), 10_000_000);
        assert_eq!(ea, ec);
        let received = air.take_received(b, 0, ec);
        assert_eq!(received.len(), 1);
        assert_eq!(received[0].mpdu, good, "strong signal captured");
        let ack = air.take_received(a, 0, ec + TURNAROUND_NS + airtime_ns(5));
        assert_eq!(ack.len(), 1, "only the captured frame has an ACK");
    }

    #[test]
    fn capture_and_cca_handle_extreme_power_differences() {
        fn run(
            wanted_tx: i16,
            wanted_loss: i16,
            other_tx: i16,
            other_loss: i16,
            margin: f64,
        ) -> bool {
            let air = Ieee802154AirBus::with_link_budget(margin);
            let (a, b, c) = (
                air.register().unwrap(),
                air.register().unwrap(),
                air.register().unwrap(),
            );
            air.set_filter(b, &node(ext(2)));
            let radio = RadioPhy {
                tx_power_dbm: wanted_tx,
                sensitivity_dbm: i16::MIN,
                cca_threshold_dbm: i16::MAX,
            };
            air.set_radio_phy(a, radio).unwrap();
            air.set_radio_phy(b, radio).unwrap();
            air.set_radio_phy(
                c,
                RadioPhy {
                    tx_power_dbm: other_tx,
                    ..radio
                },
            )
            .unwrap();
            air.set_path_loss(a, b, wanted_loss).unwrap();
            air.set_path_loss(c, b, other_loss).unwrap();
            let wanted = unicast(ext(2), ext(1), 1, false);
            let end = air.transmit(a, 0x0B, wanted.clone(), 0);
            air.transmit(c, 0x0B, unicast(ext(2), ext(3), 2, false), 0);
            let strongest = (i32::from(wanted_tx) - i32::from(wanted_loss))
                .max(i32::from(other_tx) - i32::from(other_loss));
            assert_eq!(
                air.cca_busy(b, 0x0B, 0, end),
                strongest == i32::from(i16::MAX)
            );
            assert_eq!(air.on_air_rssi_dbm(b, 0x0B, 1), Some(strongest));
            air.take_received(b, 0, end)
                .iter()
                .any(|f| f.mpdu == wanted)
        }

        // The second link reaches the accepted minimum received power.
        assert!(run(10, 0, -1, i16::MAX, 6.0));
        // The inverse difference also exceeds i16, and must lose to the interferer.
        assert!(!run(-1, i16::MAX, i16::MAX, 0, 6.0));
        // An extreme but finite margin still distinguishes very weak energy from none.
        assert!(!run(10, 0, -1, i16::MAX, 40_000.0));
    }

    #[test]
    fn rssi_and_cca_preserve_single_signal_at_power_boundaries() {
        for power in [i16::MIN, i16::MAX] {
            let air = Ieee802154AirBus::with_link_budget(6.0);
            let (a, b) = (air.register().unwrap(), air.register().unwrap());
            let radio = RadioPhy {
                tx_power_dbm: power,
                sensitivity_dbm: i16::MIN,
                cca_threshold_dbm: power,
            };
            air.set_radio_phy(a, radio).unwrap();
            air.set_radio_phy(b, radio).unwrap();
            air.set_path_loss(a, b, 0).unwrap();
            let end = air.transmit(a, 0x0B, with_fcs(vec![2, 0, 1]), 0);
            assert!(air.cca_busy(b, 0x0B, 0, end));
            assert_eq!(air.on_air_rssi_dbm(b, 0x0B, 1), Some(i32::from(power)));
        }
    }

    #[test]
    fn received_power_below_i16_min_keeps_sensitivity_cca_and_capture_faithful() {
        fn run(wanted_loss: i16, other_loss: Option<i16>) -> (i32, i32, bool, bool) {
            let air = Ieee802154AirBus::with_link_budget(0.5);
            let (a, b, c) = (
                air.register().unwrap(),
                air.register().unwrap(),
                air.register().unwrap(),
            );
            air.set_filter(b, &node(ext(2)));
            let radio = RadioPhy {
                tx_power_dbm: i16::MIN,
                sensitivity_dbm: i16::MIN,
                cca_threshold_dbm: i16::MIN,
            };
            for id in [a, b, c] {
                air.set_radio_phy(id, radio).unwrap();
            }
            air.set_path_loss(a, b, wanted_loss).unwrap();
            if let Some(loss) = other_loss {
                air.set_path_loss(c, b, loss).unwrap();
            }
            let wanted = unicast(ext(2), ext(1), 1, false);
            let end = air.transmit(a, 0x0B, wanted.clone(), 0);
            if other_loss.is_some() {
                air.transmit(c, 0x0B, unicast(ext(2), ext(3), 2, false), 0);
            }
            let power = air.link_rx_power_dbm(a, b).unwrap();
            let rssi = air.on_air_rssi_dbm(b, 0x0B, 1).unwrap();
            let busy = air.cca_busy(b, 0x0B, 0, end);
            let received = air
                .take_received(b, 0, end)
                .iter()
                .any(|f| f.mpdu == wanted);
            (power, rssi, busy, received)
        }

        assert_eq!(run(1, None), (-32769, -32769, false, false));
        assert_eq!(run(0, None), (-32768, -32768, true, true));
        // The weaker interferer is 1 dB below the wanted signal, so a
        // 0.5 dB capture margin succeeds even across the i16 boundary.
        assert_eq!(run(0, Some(1)), (-32768, -32765, true, true));
        // Two individually sub-threshold signals can still make CCA busy.
        assert_eq!(run(1, Some(1)), (-32769, -32766, true, false));
    }

    #[test]
    fn link_budget_without_calibration_is_disconnected() {
        // Negative control: enabling the link budget never invents a link.
        let air = Ieee802154AirBus::with_link_budget(6.0);
        let (a, b) = (air.register().unwrap(), air.register().unwrap());
        air.set_filter(a, &node(ext(1)));
        air.set_filter(b, &node(ext(2)));
        let end = air.transmit(a, 0x0B, unicast(ext(2), ext(1), 1, true), 0);
        assert!(!air.cca_busy(b, 0x0B, 0, end));
        assert!(air.take_received(b, 0, end).is_empty());
        assert!(air.take_received(a, 0, end + 1_000_000).is_empty());
        assert_eq!(air.link_drops(), 1);
        // Groups without a group path loss stay disconnected too. RF
        // configuration is immutable after the first transmission, so the
        // calibration gets its own medium, configured before it transmits.
        let air = Ieee802154AirBus::with_link_budget(6.0);
        let (a, b) = (air.register().unwrap(), air.register().unwrap());
        set_test_radio_phy(&air, &[a, b]);
        air.set_radio_group(a, 0).unwrap();
        air.set_radio_group(b, 1).unwrap();
        air.set_group_path_loss(1, 0, 60).unwrap();
        assert_eq!(
            air.link_rx_power_dbm(a, b),
            None,
            "only 1 -> 0 was declared"
        );
        assert_eq!(air.link_rx_power_dbm(b, a), Some(-60));
        assert_eq!(
            Ieee802154AirBus::new().set_radio_group(0, 0),
            Err("link budget not enabled")
        );
        assert!(Ieee802154AirBus::with_link_budget(1.0)
            .set_group_path_loss(0, 1, -1)
            .is_err());
    }

    /// Two cells (router + sensor each) on one shared bus. Returns how many
    /// frames from its own sensor each router decoded when both sensors transmit at the same instant.
    fn two_cells(inter_cell_loss: Option<i16>, second_channel: u32) -> (usize, usize) {
        let air = Ieee802154AirBus::with_listening_snapshot();
        air.enable_link_budget(6.0).unwrap();
        let ids: Vec<usize> = (0..4).map(|_| air.register().unwrap()).collect();
        let (r0, s0, r1, s1) = (ids[0], ids[1], ids[2], ids[3]);
        set_test_radio_phy(&air, &ids);
        for (id, cell, channel) in [
            (r0, 0, 0x0B),
            (s0, 0, 0x0B),
            (r1, 1, second_channel),
            (s1, 1, second_channel),
        ] {
            air.set_radio_group(id, cell).unwrap();
            let mut f = node(ext(id as u8 + 1));
            f.channel = channel;
            air.set_filter(id, &f);
        }
        air.set_group_path_loss(0, 0, 60).unwrap();
        air.set_group_path_loss(1, 1, 60).unwrap();
        if let Some(loss) = inter_cell_loss {
            air.set_group_path_loss(0, 1, loss).unwrap();
            air.set_group_path_loss(1, 0, loss).unwrap();
        }
        let e0 = air.transmit(
            s0,
            0x0B,
            unicast(ext(r0 as u8 + 1), ext(s0 as u8 + 1), 1, true),
            0,
        );
        air.transmit(
            s1,
            second_channel,
            unicast(ext(r1 as u8 + 1), ext(s1 as u8 + 1), 2, true),
            0,
        );
        let own = |rx: usize, sensor: usize| {
            air.take_received(rx, 0, e0)
                .iter()
                .filter(|f| f.source == sensor)
                .count()
        };
        (own(r0, s0), own(r1, s1))
    }

    #[test]
    fn shared_bus_group_loss_models_cross_cell_interference() {
        // Equal intra- and inter-cell loss: both routers see a collision.
        assert_eq!(two_cells(Some(60), 0x0B), (0, 0));
        // Interference 20 dB below the wanted signal: capture at both routers.
        assert_eq!(two_cells(Some(80), 0x0B), (1, 1));
        // Negative controls: no declared coupling, or orthogonal channels.
        assert_eq!(two_cells(None, 0x0B), (1, 1));
        assert_eq!(two_cells(Some(60), 0x0C), (1, 1));
    }

    #[test]
    fn pair_path_loss_overrides_group_path_loss() {
        let air = Ieee802154AirBus::with_link_budget(6.0);
        let (a, b) = (air.register().unwrap(), air.register().unwrap());
        set_test_radio_phy(&air, &[a, b]);
        air.set_radio_group(a, 7).unwrap();
        air.set_radio_group(b, 7).unwrap();
        air.set_group_path_loss(7, 7, 90).unwrap();
        assert_eq!(air.link_rx_power_dbm(a, b), Some(-90));
        assert_eq!(air.link_rx_power_dbm(a, a), None, "no self link");
        air.set_path_loss(a, b, 40).unwrap();
        assert_eq!(air.link_rx_power_dbm(a, b), Some(-40));
        assert_eq!(air.link_rx_power_dbm(b, a), Some(-90));
    }

    #[test]
    fn cca_window_is_half_open_and_uses_the_calibrated_threshold() {
        let ideal = Ieee802154AirBus::new();
        let (a, b) = (ideal.register().unwrap(), ideal.register().unwrap());
        let end = ideal.transmit(a, 0x0B, unicast(ext(2), ext(1), 1, false), 1_000);
        assert!(ideal.cca_busy(b, 0x0B, 0, 1_001));
        assert!(!ideal.cca_busy(b, 0x0B, 0, 1_000), "ends at first bit");
        assert!(
            !ideal.cca_busy(b, 0x0B, end, end + CCA_NS),
            "starts at last bit"
        );
        assert!(!ideal.cca_busy(a, 0x0B, 0, end), "own frame");
        assert!(!ideal.cca_busy(b, 0x0C, 0, end), "other channel");

        let air = Ieee802154AirBus::with_link_budget(6.0);
        let (a, b) = (air.register().unwrap(), air.register().unwrap());
        set_test_radio_phy(&air, &[a, b]);
        air.set_path_loss(a, b, 85).unwrap();
        let end = air.transmit(a, 0x0B, unicast(ext(2), ext(1), 1, false), 0);
        assert!(air.cca_busy(b, 0x0B, 0, end), "-85 dBm reaches -85 dBm");
        let weak = Ieee802154AirBus::with_link_budget(6.0);
        let (a, b) = (weak.register().unwrap(), weak.register().unwrap());
        set_test_radio_phy(&weak, &[a, b]);
        weak.set_path_loss(a, b, 86).unwrap();
        let end = weak.transmit(a, 0x0B, unicast(ext(2), ext(1), 1, false), 0);
        assert!(
            !weak.cca_busy(b, 0x0B, 0, end),
            "-86 dBm is below threshold"
        );
    }

    #[test]
    fn csma_backoff_follows_the_802_15_4_exponent_rules() {
        let csma = CsmaCa::default();
        assert_eq!((csma.min_be, csma.max_be, csma.max_backoffs), (3, 5, 4));
        assert!(csma.validate().is_ok());
        assert_eq!(csma.backoff_ns(0, u64::MAX), 7 * UNIT_BACKOFF_NS);
        assert_eq!(csma.backoff_ns(1, u64::MAX), 15 * UNIT_BACKOFF_NS);
        assert_eq!(csma.backoff_ns(2, u64::MAX), 31 * UNIT_BACKOFF_NS);
        assert_eq!(
            csma.backoff_ns(4, u64::MAX),
            31 * UNIT_BACKOFF_NS,
            "BE capped"
        );
        assert_eq!(csma.backoff_ns(0, 8), 0);
        let zero = CsmaCa { min_be: 0, ..csma };
        assert_eq!(zero.backoff_ns(0, u64::MAX), 0, "macMinBE 0 skips backoff");
        for bad in [
            CsmaCa { max_be: 2, ..csma },
            CsmaCa { max_be: 9, ..csma },
            CsmaCa { min_be: 6, ..csma },
            CsmaCa {
                max_backoffs: 6,
                ..csma
            },
        ] {
            assert!(bad.validate().is_err(), "{bad:?}");
        }
    }

    #[test]
    fn late_receiver_keeps_overlapping_energy_after_others_consume_it() {
        let air = Ieee802154AirBus::with_listening_snapshot();
        air.enable_link_budget(6.0).unwrap();
        let ids: Vec<usize> = (0..4).map(|_| air.register().unwrap()).collect();
        let (a, c, x, r) = (ids[0], ids[1], ids[2], ids[3]);
        set_test_radio_phy(&air, &ids);
        for (from, to) in [(a, r), (c, r), (a, x), (c, x), (x, a)] {
            air.set_path_loss(from, to, 60).unwrap();
        }
        air.set_filter(x, &node(ext(3)));
        // r starts listening after c's frame was pushed: it is not in that
        // frame's audience, but the energy still reaches it.
        let ec = air.transmit(c, 0x0B, unicast(ext(3), ext(2), 1, false), 0);
        air.set_filter(r, &node(ext(4)));
        air.transmit(a, 0x0B, unicast(ext(4), ext(1), 2, false), 1_000);
        assert!(
            air.take_received(x, 0, ec + 1_000).is_empty(),
            "x saw the collision"
        );
        // Later traffic advances the air past c's frame by far more than a PPDU.
        let mut t = 100_000_000;
        for seq in 3..10 {
            let end = air.transmit(x, 0x0B, unicast(ext(1), ext(3), seq, false), t);
            air.take_received(a, 0, end);
            t = end + 10_000_000;
        }
        let late = air.take_received(r, 0, 1_000 + ec);
        assert!(
            late.is_empty(),
            "late consumer must still see the collision"
        );
    }

    #[test]
    fn abandoning_unfinished_frames_releases_only_frames_after_now() {
        let air = Ieee802154AirBus::with_listening_snapshot();
        let (a, b) = (air.register().unwrap(), air.register().unwrap());
        air.set_filter(b, &node(ext(2)));
        let e1 = air.transmit(a, 0x0B, unicast(ext(2), ext(1), 1, false), 0);
        let e2 = air.transmit(a, 0x0B, unicast(ext(2), ext(1), 2, false), e1);
        // b sleeps while the second frame is still on the air.
        assert_eq!(air.abandon_unfinished(b, e1), 1);
        let got = air.take_received(b, 0, e2);
        assert_eq!(got.len(), 1, "the finished frame is still deliverable");
        assert_eq!(got[0].mpdu[2], 1);
        assert_eq!(air.abandon_unfinished(b, e1), 0, "idempotent");
        assert!(air.take_received(b, 0, u64::MAX).is_empty(), "never late");
        // Negative control: without abandoning, b would consume it later.
        let air = Ieee802154AirBus::with_listening_snapshot();
        let (a, b) = (air.register().unwrap(), air.register().unwrap());
        air.set_filter(b, &node(ext(2)));
        air.transmit(a, 0x0B, unicast(ext(2), ext(1), 2, false), 0);
        assert_eq!(air.take_received(b, 0, u64::MAX).len(), 1);
    }

    /// Wanted frame from `a` at -50 dBm at `b`; two ACK-length interferers
    /// from `c` and `d` at -57 dBm each (7 dB below, margin 6 dB). Returns
    /// whether `b` decoded the wanted frame.
    fn wanted_survives(c_start: u64, d_start: u64) -> bool {
        let air = Ieee802154AirBus::with_link_budget(6.0);
        let ids: Vec<usize> = (0..4).map(|_| air.register().unwrap()).collect();
        let (a, b, c, d) = (ids[0], ids[1], ids[2], ids[3]);
        set_test_radio_phy(&air, &ids);
        air.set_filter(b, &node(ext(2)));
        air.set_path_loss(a, b, 50).unwrap();
        air.set_path_loss(c, b, 57).unwrap();
        air.set_path_loss(d, b, 57).unwrap();
        let wanted = unicast(ext(2), ext(1), 1, false);
        let end = air.transmit(a, 0x0B, wanted.clone(), 0);
        let short = with_fcs(vec![2, 0, 9]);
        assert!(c_start + airtime_ns(5) < end && d_start + airtime_ns(5) < end);
        air.transmit(c, 0x0B, short.clone(), c_start);
        air.transmit(d, 0x0B, short, d_start);
        air.take_received(b, 0, end)
            .iter()
            .any(|f| f.source == a && f.mpdu == wanted)
    }

    #[test]
    fn capture_sums_only_simultaneous_interferers() {
        // Sequential weak interferers never add: each is 7 dB below.
        assert!(wanted_survives(100_000, 500_000));
        // Back-to-back at the same instant boundary is still disjoint.
        assert!(wanted_survives(100_000, 100_000 + airtime_ns(5)));
        // Negative controls: the same two interferers on the air together
        // sum to 4 dB below the wanted frame, under the 6 dB margin.
        assert!(!wanted_survives(100_000, 100_000));
        assert!(!wanted_survives(100_000, 300_000));
    }

    /// Two radios at -88 dBm each at `b` (CCA threshold -85 dBm).
    fn cca_pair(second_start: u64) -> (Ieee802154AirBus, usize) {
        let air = Ieee802154AirBus::with_link_budget(6.0);
        let ids: Vec<usize> = (0..3).map(|_| air.register().unwrap()).collect();
        set_test_radio_phy(&air, &ids);
        air.set_path_loss(ids[0], ids[2], 88).unwrap();
        air.set_path_loss(ids[1], ids[2], 88).unwrap();
        let short = with_fcs(vec![2, 0, 9]);
        air.transmit(ids[0], 0x0B, short.clone(), 0);
        air.transmit(ids[1], 0x0B, short, second_start);
        (air, ids[2])
    }

    #[test]
    fn cca_sums_concurrent_energy_but_not_disjoint_frames() {
        let window = (0, 2 * airtime_ns(5));
        // Concurrent: -88 dBm + -88 dBm = -84.99 dBm reaches -85 dBm.
        let (air, b) = cca_pair(100_000);
        assert!(air.cca_busy(b, 0x0B, window.0, window.1));
        assert_eq!(air.on_air(b, 0x0B, 150_000), Some((0, airtime_ns(5))));
        assert!(air.on_air(b, 0x0B, 50_000).is_none(), "one frame alone");
        assert_eq!(air.on_air_rssi_dbm(b, 0x0B, 150_000), Some(-85));
        // Negative control: the same frames one after the other.
        let (air, b) = cca_pair(airtime_ns(5));
        assert!(!air.cca_busy(b, 0x0B, window.0, window.1));
        assert!(air.on_air(b, 0x0B, airtime_ns(5)).is_none());
        assert_eq!(air.on_air_rssi_dbm(b, 0x0B, 100_000), Some(-88));
    }

    #[test]
    fn legacy_medium_releases_frames_for_sleeping_endpoints() {
        fn run(release: bool) -> (u64, usize) {
            let air = Ieee802154AirBus::new();
            let (a, b, sleeper) = (
                air.register().unwrap(),
                air.register().unwrap(),
                air.register().unwrap(),
            );
            air.set_filter(b, &node(ext(2)));
            let mut now = 0;
            for i in 0..3 * AIR_DEPTH as u64 {
                now = air.transmit(a, 0x0B, with_fcs(vec![2, 0, i as u8]), i * 1_000_000);
                assert_eq!(air.take_received(b, 0, now).len(), 1);
                if release {
                    air.release_unheard(&[(sleeper, 0, now)]);
                }
            }
            let pending = air.inner.lock().unwrap().frames.len();
            assert_eq!(air.release_unheard(&[(b, 0, now)]), 0, "b listens");
            (air.pending_evictions(), pending)
        }
        assert_eq!(run(true), (0, 0));
        // Negative control: without the lifecycle the sleeper pins frames.
        assert_eq!(run(false), (2 * AIR_DEPTH as u64, AIR_DEPTH));
    }

    #[test]
    fn release_keeps_finished_frames_and_frames_after_the_sleepers_clock() {
        let air = Ieee802154AirBus::new();
        let (a, s) = (air.register().unwrap(), air.register().unwrap());
        let mut f = node(ext(2));
        air.set_filter(s, &f);
        let e1 = air.transmit(a, 0x0B, with_fcs(vec![2, 0, 1]), 0);
        // s stops listening after frame 1 ended; frame 2 starts after s's clock.
        f.listening = false;
        air.set_filter(s, &f);
        let e2 = air.transmit(a, 0x0B, with_fcs(vec![2, 0, 2]), 10_000_000);
        assert_eq!(air.release_unheard(&[(s, e1, 5_000_000)]), 0);
        // s wakes before frame 2 in its own timeline and gets both frames.
        f.listening = true;
        air.set_filter(s, &f);
        let got = air.take_received(s, 0, e2);
        assert_eq!(got.iter().map(|f| f.mpdu[2]).collect::<Vec<_>>(), [1, 2]);
        // Negative control: once s's clock passes the first bit while asleep.
        f.listening = false;
        air.set_filter(s, &f);
        air.transmit(a, 0x0B, with_fcs(vec![2, 0, 3]), 20_000_000);
        assert_eq!(air.release_unheard(&[(s, e2, 20_000_001)]), 1);
        assert!(air.take_received(s, 0, u64::MAX).is_empty());
        assert!(air.inner.lock().unwrap().frames.is_empty());
    }

    /// A (1) -> B (2) data D1, C (3) -> D (4) data D2 during B's ACK slot,
    /// and optionally E's (5) non-AR frame D3 colliding with D1 at B. B's
    /// ACK reaches D 10 dB above D2. Returns (ACKs at A, ACKs at C).
    fn ack_chain(with_d3: bool, query_before_d3: bool) -> (usize, usize) {
        let air = Ieee802154AirBus::with_link_budget(6.0);
        let ids: Vec<usize> = (0..5).map(|_| air.register().unwrap()).collect();
        let [a, b, c, d, e] = ids[..] else {
            unreachable!()
        };
        for (id, addr) in ids.iter().zip(1..) {
            air.set_filter(*id, &node(ext(addr)));
        }
        set_test_radio_phy(&air, &ids);
        for (from, to, loss) in [(a, b, 70), (b, a, 70), (e, b, 70), (c, d, 80), (b, d, 70)] {
            air.set_path_loss(from, to, loss).unwrap();
        }
        air.set_path_loss(d, c, 70).unwrap();
        let e1 = air.transmit(a, 0x0B, unicast(ext(2), ext(1), 1, true), 0);
        let d2_start = e1 + TURNAROUND_NS + 50_000;
        let e2 = air.transmit(c, 0x0B, unicast(ext(4), ext(3), 2, true), d2_start);
        let ack2_end = e2 + TURNAROUND_NS + airtime_ns(5);
        if query_before_d3 {
            // ACKs up to D2's ACK start are decided before D3 is pushed.
            assert!(air.on_air(c, 0x0B, e2 + TURNAROUND_NS).is_none());
        }
        if with_d3 {
            air.transmit(e, 0x0B, unicast(ext(9), ext(5), 3, false), e1 - 100_000);
        }
        let acks = |rx: usize, seq: u8| {
            air.take_received(rx, 0, ack2_end)
                .iter()
                .filter(|f| f.mpdu.len() == 5 && f.mpdu[2] == seq)
                .count()
        };
        let counts = (acks(a, 1), acks(c, 2));
        let traced = air
            .trace_snapshot()
            .iter()
            .filter(|f| f.mpdu.len() == 5)
            .count();
        assert_eq!(traced, counts.0 + counts.1, "trace matches the sent ACKs");
        counts
    }

    #[test]
    fn withdrawn_ack_energy_lets_a_later_frame_be_acknowledged() {
        // Negative control: B's ACK to D1 masks D2 at D, so D cannot ACK.
        assert_eq!(ack_chain(false, false), (1, 0));
        // D3 kills D1 at B: B sends no ACK, D decodes D2 and ACKs it,
        // whether D3 is pushed before the ACKs are decided or after.
        assert_eq!(ack_chain(true, false), (0, 1));
        assert_eq!(ack_chain(true, true), (0, 1));
    }

    #[test]
    fn ack_follows_the_receiver_settings_while_the_frame_is_on_the_air() {
        let start = 1_000_000;
        // (settings change time, listening after it) -> ACK expected.
        let cases = [
            (None, true),
            (Some((start - 100_000, false)), false),
            (Some((start + 10_000, false)), false),
            (Some((start - 50_000, true)), true),
            (Some((start + 10_000, true)), false),
        ];
        for (k, &(change, ack)) in cases.iter().enumerate() {
            let air = Ieee802154AirBus::new();
            let a = air.register().unwrap();
            let b = air.register().unwrap();
            let mut f = node(ext(2));
            // Before the change, b is in the opposite state.
            f.listening = change.is_none_or(|(_, on)| !on);
            air.set_filter_at(b, &f, 0);
            let end = air.transmit(a, 0x0B, unicast(ext(2), ext(1), 4, true), start);
            if let Some((at, on)) = change {
                // Published after the push, as by a radio whose clock is behind.
                f.listening = on;
                air.set_filter_at(b, &f, at);
            }
            // Turning off after the last bit does not withdraw the ACK.
            f.listening = false;
            air.set_filter_at(b, &f, end);
            let acked = !air
                .take_received(a, 0, end + TURNAROUND_NS + airtime_ns(5))
                .is_empty();
            assert_eq!(acked, ack, "case {k}");
        }
    }

    #[test]
    fn late_first_query_keeps_the_receive_settings_of_the_decided_frame() {
        for delay in [0, 10 * ACK_LOOKBACK_NS] {
            let air = Ieee802154AirBus::new();
            let a = air.register().unwrap();
            let b = air.register().unwrap();
            let mut f = node(ext(2));
            air.set_filter_at(b, &f, 0);
            let start = 1_000_000;
            let end = air.transmit(a, 0x0B, unicast(ext(2), ext(1), 5, true), start);
            // b leaves the channel mid-frame and comes back before the end.
            f.channel = 0x0C;
            air.set_filter_at(b, &f, start + 100_000);
            f.channel = 0x0B;
            air.set_filter_at(b, &f, start + 200_000);
            // The first query is far after the frame: the only request.
            let now = end + TURNAROUND_NS + airtime_ns(5) + delay;
            assert!(air.take_received(a, 0, now).is_empty(), "delay {delay}");
            // The RX FIFO decision, made after the ACK decision, agrees.
            let rx = air.take_received(b, 0, now);
            assert_eq!(rx.len(), 1);
            assert!(!air.heard_throughout(b, &rx[0]), "delay {delay}");
        }
    }

    /// a acks one frame from b; both consume everything. Then b publishes
    /// `changes` alternating timed settings 100 µs apart with no time
    /// query, optionally declaring progress after each one.
    fn sustained_settings(changes: u64, watermark: bool) -> (Ieee802154AirBus, usize) {
        let air = Ieee802154AirBus::new();
        let a = air.register().unwrap();
        let b = air.register().unwrap();
        let mut f = node(ext(2));
        air.set_filter_at(b, &f, 0);
        let end = air.transmit(a, 0x0B, unicast(ext(2), ext(1), 6, true), 1_000_000);
        let ack_end = end + TURNAROUND_NS + airtime_ns(5);
        assert_eq!(air.take_received(a, 0, ack_end).len(), 1);
        assert_eq!(air.take_received(b, 0, ack_end).len(), 1);
        for i in 0..changes {
            let t = ack_end + i * 100_000;
            f.channel = if i % 2 == 0 { 0x0C } else { 0x0B };
            air.set_filter_at(b, &f, t);
            if watermark {
                air.set_progress_watermark(t);
            }
        }
        (air, b)
    }

    #[test]
    fn declared_progress_bounds_receive_history_without_time_queries() {
        let (air, b) = sustained_settings(2_000, true);
        {
            let inner = air.inner.lock().unwrap();
            assert!(inner.resolved.is_empty(), "the decided ACK is final");
            assert!(
                inner.rx_history[b].len() <= 2,
                "{}",
                inner.rx_history[b].len()
            );
        }
        assert_eq!(air.history_evictions(), 0);
        assert_eq!(air.late_publications(), 0);
        // Without declared progress nothing is assumed final: the history is
        // bounded by depth and every dropped setting is reported.
        let (air, b) = sustained_settings(2_000, false);
        assert_eq!(
            air.inner.lock().unwrap().rx_history[b].len(),
            MAX_RX_HISTORY
        );
        assert_eq!(air.history_evictions(), 2_000 - MAX_RX_HISTORY as u64);
        assert_eq!(air.inner.lock().unwrap().resolved.len(), 1);
    }

    #[test]
    fn a_later_ack_decision_keeps_the_history_of_an_unconsumed_frame() {
        let air = Ieee802154AirBus::new();
        let a = air.register().unwrap();
        let b = air.register().unwrap();
        let mut f = node(ext(2));
        air.set_filter_at(b, &f, 0);
        // F1 (no ACK request): b leaves the channel mid-frame and returns.
        let s1 = 1_000_000;
        let e1 = air.transmit(a, 0x0B, unicast(ext(2), ext(1), 1, false), s1);
        f.channel = 0x0C;
        air.set_filter_at(b, &f, s1 + 100_000);
        f.channel = 0x0B;
        air.set_filter_at(b, &f, s1 + 200_000);
        // F2 (ACK request) long after F1; its ACK is decided before b
        // consumes either frame.
        let s2 = e1 + 10 * ACK_LOOKBACK_NS;
        let e2 = air.transmit(a, 0x0B, unicast(ext(2), ext(1), 2, true), s2);
        let now = e2 + TURNAROUND_NS + airtime_ns(5);
        let acks = air.take_received(a, 0, now);
        assert_eq!(acks.len(), 1);
        assert_eq!(acks[0].mpdu[2], 2);
        let rx = air.take_received_heard(b, 0, now);
        let heard: Vec<(u8, bool)> = rx.iter().map(|(f, h)| (f.mpdu[2], *h)).collect();
        assert_eq!(heard, [(1, false), (2, true)]);
    }

    /// a -> b data with an ACK request; the first time query comes far
    /// after the frame. Then c publishes an equal-power frame overlapping
    /// it at b. Returns (ACKs at a, late publications).
    fn late_interferer(declare_progress: bool) -> (usize, u64) {
        let air = Ieee802154AirBus::with_link_budget(6.0);
        let (a, b, c) = (
            air.register().unwrap(),
            air.register().unwrap(),
            air.register().unwrap(),
        );
        for (id, addr) in [(a, 1), (b, 2), (c, 3)] {
            air.set_filter(id, &node(ext(addr)));
        }
        set_test_radio_phy(&air, &[a, b, c]);
        for (from, to) in [(a, b), (c, b), (b, a), (b, c)] {
            air.set_path_loss(from, to, 60).unwrap();
        }
        let start = 10_000_000;
        let end = air.transmit(a, 0x0B, unicast(ext(2), ext(1), 5, true), start);
        let late = end + TURNAROUND_NS + airtime_ns(5) + 10 * ACK_LOOKBACK_NS;
        air.resolve_acks(late);
        if declare_progress {
            air.set_progress_watermark(late);
        }
        air.transmit(c, 0x0B, unicast(ext(9), ext(3), 6, false), start);
        let acks = air
            .take_received(a, 0, late)
            .iter()
            .filter(|f| f.mpdu.len() == 5)
            .count();
        let traced = air
            .trace_snapshot()
            .iter()
            .filter(|f| f.mpdu.len() == 5)
            .count();
        assert_eq!(traced, acks, "trace matches the sent ACKs");
        (acks, air.late_publications())
    }

    #[test]
    fn a_late_interferer_withdraws_an_ack_decided_by_a_late_first_query() {
        // Query time is not progress: the decision stays revisable.
        assert_eq!(late_interferer(false), (0, 0));
        // Declared progress makes it final; breaking the promise is reported.
        assert_eq!(late_interferer(true), (1, 1));
    }

    /// a -> b data with an ACK request. The ACK is decided first; then b
    /// publishes a timed setting, effective at `at`, that changes whether
    /// it listened while the frame was on the air. Optionally a and b
    /// consume everything before that. Returns (ACKs at a, ACKs in the
    /// trace, late publications).
    fn late_setting(before: bool, after: bool, at: u64, consume_first: bool) -> [u64; 3] {
        let air = Ieee802154AirBus::new();
        let a = air.register().unwrap();
        let b = air.register().unwrap();
        let mut f = node(ext(2));
        f.listening = before;
        air.set_filter_at(b, &f, 0);
        let end = air.transmit(a, 0x0B, unicast(ext(2), ext(1), 7, true), 1_000_000);
        let ack_end = end + TURNAROUND_NS + airtime_ns(5);
        air.resolve_acks(ack_end);
        let mut acks = 0;
        if consume_first {
            acks += air.take_received(a, 0, ack_end).len();
            air.take_received(b, 0, ack_end);
        }
        f.listening = after;
        air.set_filter_at(b, &f, at);
        acks += air.take_received(a, 0, ack_end).len();
        let traced = air
            .trace_snapshot()
            .iter()
            .filter(|f| f.mpdu.len() == 5)
            .count();
        [acks as u64, traced as u64, air.late_publications()]
    }

    #[test]
    fn a_late_timed_setting_revises_a_decided_ack() {
        let start = 1_000_000;
        // Negative control: the same settings published again change nothing.
        assert_eq!(late_setting(true, true, start + 10_000, false), [1, 1, 0]);
        // b turned off during the frame: the decided ACK is withdrawn.
        assert_eq!(late_setting(true, false, start + 10_000, false), [0, 0, 0]);
        // b turned on before the first bit: the missing ACK is created.
        assert_eq!(late_setting(false, true, start - 50_000, false), [1, 1, 0]);
        // A setting after the last bit changes nothing.
        let end = start + airtime_ns(unicast(ext(2), ext(1), 7, true).len());
        assert_eq!(late_setting(true, false, end, false), [1, 1, 0]);
        // Every radio already consumed the ACK: it is neither withdrawn nor
        // sent twice, and the lost revision is reported.
        assert_eq!(late_setting(true, false, start + 10_000, true), [1, 1, 1]);
    }

    /// c's frame I reaches b at the same power as a's frames. a and b stop
    /// listening before I ends, so no radio decides on I; optionally c then
    /// sends a far-future frame, after which the air reclaims I's energy.
    /// a's late frame overlaps I at b. Returns (a's frames that b decodes,
    /// late publications).
    fn late_overlap(far_future: bool) -> (usize, u64) {
        let air = Ieee802154AirBus::with_link_budget(6.0);
        let (a, b, c) = (
            air.register().unwrap(),
            air.register().unwrap(),
            air.register().unwrap(),
        );
        for (id, addr) in [(a, 1), (b, 2), (c, 3)] {
            air.set_filter(id, &node(ext(addr)));
        }
        set_test_radio_phy(&air, &[a, b, c]);
        for (from, to) in [(a, b), (c, b)] {
            air.set_path_loss(from, to, 60).unwrap();
        }
        let start = 10_000_000;
        air.transmit(c, 0x0B, unicast(ext(9), ext(3), 1, false), start);
        for id in [a, b] {
            air.abandon_unfinished(id, start);
        }
        if far_future {
            let far = start + 100 * MAX_PPDU_NS;
            let far_end = air.transmit(c, 0x0B, unicast(ext(9), ext(3), 2, false), far);
            for id in [a, b] {
                air.abandon_unfinished(id, far);
            }
            // The source's query reclaims I.
            air.take_received(c, 0, far_end);
            assert!(
                air.inner
                    .lock()
                    .unwrap()
                    .frames
                    .iter()
                    .all(|p| p.frame.seq != 0),
                "I's energy is reclaimed"
            );
        }
        let late_end = air.transmit(a, 0x0B, unicast(ext(9), ext(1), 3, false), start + 100_000);
        let decoded = air
            .take_received(b, 0, late_end)
            .iter()
            .filter(|f| f.source == a)
            .count();
        (decoded, air.late_publications())
    }

    #[test]
    fn a_late_frame_over_reclaimed_energy_is_reported() {
        // Negative control: I's retained energy masks the late frame at b.
        assert_eq!(late_overlap(false), (0, 0));
        // Reclaimed after an unrelated far-future frame: the late frame
        // decodes without I, and the loss of fidelity is reported.
        assert_eq!(late_overlap(true), (1, 1));
    }

    /// a -> b data with an ACK request; b publishes a timed setting during
    /// the frame that changes `FRMCTRL1.PENDING_OR` from `before` to
    /// `after`, after the ACK is decided. Optionally a and b consume
    /// everything first. Returns (ACK MPDUs at a, ACK MPDUs in the trace,
    /// late publications).
    fn late_pending(
        before: bool,
        after: bool,
        consume_first: bool,
    ) -> (Vec<Vec<u8>>, Vec<Vec<u8>>, u64) {
        let air = Ieee802154AirBus::new();
        let a = air.register().unwrap();
        let b = air.register().unwrap();
        let mut f = node(ext(2));
        f.ack_pending = before;
        air.set_filter_at(b, &f, 0);
        let start = 1_000_000;
        let end = air.transmit(a, 0x0B, unicast(ext(2), ext(1), 7, true), start);
        let ack_end = end + TURNAROUND_NS + airtime_ns(5);
        air.resolve_acks(ack_end);
        let mut acks: Vec<Vec<u8>> = Vec::new();
        if consume_first {
            acks.extend(air.take_received(a, 0, ack_end).into_iter().map(|f| f.mpdu));
            air.take_received(b, 0, ack_end);
        }
        f.ack_pending = after;
        air.set_filter_at(b, &f, start + 10_000);
        acks.extend(air.take_received(a, 0, ack_end).into_iter().map(|f| f.mpdu));
        let traced = air
            .trace_snapshot()
            .into_iter()
            .filter(|f| f.mpdu.len() == 5)
            .map(|f| f.mpdu)
            .collect();
        (acks, traced, air.late_publications())
    }

    #[test]
    fn a_late_timed_setting_rewrites_the_ack_frame_pending_bit() {
        let (set, clear) = (ack_mpdu(7, true), ack_mpdu(7, false));
        assert_ne!(set, clear);
        assert_eq!(set[0], 0x12);
        assert_eq!(fcs(&set[..3]).to_le_bytes(), [set[3], set[4]]);
        // Negative control: the same bit published again changes nothing.
        let one = |m: &Vec<u8>| vec![m.clone()];
        assert_eq!(
            late_pending(false, false, false),
            (one(&clear), one(&clear), 0)
        );
        // Both transitions rewrite the unconsumed ACK, FCS included, in the
        // delivered frame and in the trace.
        assert_eq!(late_pending(false, true, false), (one(&set), one(&set), 0));
        assert_eq!(
            late_pending(true, false, false),
            (one(&clear), one(&clear), 0)
        );
        // The ACK was already consumed with the old bit: it is not sent
        // again, and the lost revision is reported.
        let (acks, _, late) = late_pending(false, true, true);
        assert_eq!((acks, late), (one(&clear), 1));
        let (acks, _, late) = late_pending(true, false, true);
        assert_eq!((acks, late), (one(&set), 1));
    }

    #[test]
    fn revised_blackout_ack_updates_counter_and_observer_on_withdrawal_and_restore() {
        use std::sync::{Arc, Mutex};
        for snapshot in [false, true] {
            let air = if snapshot {
                Ieee802154AirBus::with_listening_snapshot()
            } else {
                Ieee802154AirBus::new()
            };
            let (a, b) = (air.register().unwrap(), air.register().unwrap());
            let start = 1_000_000;
            let data = unicast(ext(2), ext(1), 7, true);
            let end = start + airtime_ns(data.len());
            let ack_start = end + TURNAROUND_NS;
            air.add_interference_window(0x0B, ack_start, ack_start + airtime_ns(5))
                .unwrap();
            let changes = Arc::new(Mutex::new(Vec::new()));
            let observed = Arc::clone(&changes);
            air.set_interference_observer(move |source, channel, start, added| {
                observed
                    .lock()
                    .unwrap()
                    .push((source, channel, start, added));
            })
            .unwrap();
            air.set_filter(a, &node(ext(1)));
            let mut receiver = node(ext(2));
            air.set_filter_at(b, &receiver, 0);
            air.transmit(a, 0x0B, data, start);
            air.resolve_acks(ack_start);
            assert_eq!(air.interference_drops(), 1);
            receiver.listening = false;
            air.set_filter_at(b, &receiver, start + 1);
            assert_eq!(air.interference_drops(), 0);
            assert!(!air.trace_snapshot().iter().any(|f| f.source == b));
            receiver.listening = true;
            air.set_filter_at(b, &receiver, start + 1);
            assert_eq!(air.interference_drops(), 1);
            assert_eq!(
                air.trace_snapshot()
                    .iter()
                    .filter(|f| f.source == b)
                    .count(),
                1
            );
            assert_eq!(
                *changes.lock().unwrap(),
                vec![
                    (b, 0x0B, ack_start, true),
                    (b, 0x0B, ack_start, false),
                    (b, 0x0B, ack_start, true)
                ]
            );
            assert_eq!(air.late_publications(), 0);
        }
    }

    #[test]
    fn aborted_prefix_remains_energy_and_acquisition_but_is_never_delivered() {
        for physical in [false, true] {
            let air = if physical {
                Ieee802154AirBus::with_link_budget(6.0)
            } else {
                Ieee802154AirBus::new()
            };
            let (a, b, c) = (
                air.register().unwrap(),
                air.register().unwrap(),
                air.register().unwrap(),
            );
            air.set_filter(b, &node(ext(2)));
            if physical {
                set_test_radio_phy(&air, &[a, b, c]);
                air.set_path_loss(a, b, 60).unwrap();
                air.set_path_loss(c, b, 90).unwrap();
            }
            let start = 1_000_000;
            let (_, seq) = air.transmit_tracked(a, 0x0B, unicast(ext(2), ext(1), 1, true), start);
            let abort = start + SFD_NS + 200_000;
            air.abort_transmission(seq.unwrap(), abort);
            let second_start = start + SFD_NS + 1;
            let second_end = air.transmit(c, 0x0B, unicast(ext(2), ext(3), 2, true), second_start);
            assert!(air.cca_busy(b, 0x0B, start, abort));
            assert!(!air.trace_snapshot().iter().any(|f| f.source == a));
            let received = air.take_received_heard(b, 0, second_end);
            assert!(received.iter().all(|(f, _)| f.source != a));
            assert!(received.iter().all(|(f, heard)| f.source != c || !heard));
            if !physical {
                assert!(received.iter().any(|(f, heard)| f.source == c && !heard));
            }
            air.resolve_acks(second_end + TURNAROUND_NS);
            assert!(air.trace_snapshot().iter().all(|f| f.source != b));
            assert_eq!(air.late_publications(), 0);
        }
    }

    #[test]
    fn abort_withdraws_speculative_ack_and_its_blackout_drop() {
        let air = Ieee802154AirBus::new();
        let (a, b) = (air.register().unwrap(), air.register().unwrap());
        let start = 1_000_000;
        let data = unicast(ext(2), ext(1), 7, true);
        let end = start + airtime_ns(data.len());
        let ack_start = end + TURNAROUND_NS;
        air.add_interference_window(0x0B, ack_start, ack_start + airtime_ns(5))
            .unwrap();
        air.set_filter(b, &node(ext(2)));
        let (_, seq) = air.transmit_tracked(a, 0x0B, data, start);
        air.resolve_acks(ack_start);
        assert_eq!(air.interference_drops(), 1);
        air.abort_transmission(seq.unwrap(), start + SFD_NS);
        assert_eq!(air.interference_drops(), 0);
        assert!(air.trace_snapshot().is_empty());
        air.resolve_acks(ack_start + airtime_ns(5));
        assert!(air
            .take_received(a, 0, ack_start + airtime_ns(5))
            .is_empty());
        assert!(air
            .take_received(b, 0, ack_start + airtime_ns(5))
            .is_empty());
        assert_eq!(air.late_publications(), 0);
    }

    #[test]
    fn abort_after_observation_reports_lost_causality() {
        let air = Ieee802154AirBus::new();
        let (a, b) = (air.register().unwrap(), air.register().unwrap());
        let start = 1_000_000;
        let (end, seq) = air.transmit_tracked(a, 0x0B, vec![0; 30], start);
        assert!(air.on_air(b, 0x0B, end - 1).is_some());
        air.abort_transmission(seq.unwrap(), start + SFD_NS);
        assert_eq!(air.late_publications(), 1);
        assert!(air.take_received(b, 0, end).is_empty());
    }

    #[test]
    fn resolved_ack_keeps_acquisition_history_until_settled() {
        for physical in [false, true] {
            for snapshot in [false, true] {
                let air = if snapshot {
                    Ieee802154AirBus::with_listening_snapshot()
                } else {
                    Ieee802154AirBus::new()
                };
                if physical {
                    air.enable_link_budget(6.0).unwrap();
                }
                let (a, b) = (air.register().unwrap(), air.register().unwrap());
                if physical {
                    set_test_radio_phy(&air, &[a, b]);
                    air.set_path_loss(a, b, 60).unwrap();
                    air.set_path_loss(b, a, 60).unwrap();
                }
                air.set_filter(a, &node(ext(1)));
                let mut settings = node(ext(2));
                air.set_filter_at(b, &settings, 0);
                let start = 1_000_000;
                let end = air.transmit(a, 0x0B, unicast(ext(2), ext(1), 7, true), start);
                let ack_start = end + TURNAROUND_NS;
                air.resolve_acks(ack_start);
                assert_eq!(air.take_received(b, 0, end).len(), 1);
                assert!(air
                    .inner
                    .lock()
                    .unwrap()
                    .frames
                    .iter()
                    .any(|p| p.frame.source == a));
                settings.ack_pending = true;
                air.set_filter_at(b, &settings, start + 10_000);
                let ack = ack_mpdu(7, true);
                assert!(air.trace_snapshot().iter().any(|f| f.mpdu == ack));
                assert_eq!(
                    air.take_received(a, 0, ack_start + airtime_ns(5))[0].mpdu,
                    ack
                );
                assert_eq!(air.late_publications(), 0);
                assert_eq!(air.pending_evictions(), 0);
                assert_eq!(air.history_evictions(), 0);
                air.set_progress_watermark(ack_start + airtime_ns(5));
                air.take_received(b, 0, ack_start + airtime_ns(5));
                air.take_received(a, 0, ack_start + airtime_ns(5));
                let inner = air.inner.lock().unwrap();
                assert!(inner.resolved.is_empty());
                if !physical {
                    assert!(inner.frames.is_empty());
                }
            }
        }
    }

    #[test]
    fn resolved_ack_keeps_consumed_acquisition_predecessors() {
        let air = Ieee802154AirBus::new();
        let (a, b, c) = (
            air.register().unwrap(),
            air.register().unwrap(),
            air.register().unwrap(),
        );
        air.set_filter(a, &node(ext(1)));
        let mut settings = node(ext(2));
        settings.listening = false;
        air.set_filter_at(b, &settings, 0);
        let precursor_end = air.transmit(c, 0x0B, vec![0; 25], 0);
        let start = SFD_NS + 1;
        settings.listening = true;
        air.set_filter_at(b, &settings, start);
        let end = air.transmit(a, 0x0B, unicast(ext(2), ext(1), 7, true), start);
        assert!(precursor_end > start + SFD_NS && precursor_end < end);
        air.resolve_acks(end + TURNAROUND_NS);
        for id in [a, b, c] {
            air.take_received(id, 0, end);
        }
        assert!(air
            .inner
            .lock()
            .unwrap()
            .frames
            .iter()
            .any(|p| p.frame.source == c));
        settings.ack_pending = true;
        air.set_filter_at(b, &settings, start + 10_000);
        assert!(air
            .trace_snapshot()
            .iter()
            .any(|f| f.mpdu == ack_mpdu(7, true)));
        assert_eq!(air.late_publications(), 0);
        assert_eq!(air.pending_evictions(), 0);
        assert_eq!(air.history_evictions(), 0);
    }

    /// a sends `requests` ACK-requesting frames: the first to b, the rest
    /// to c, each decided and consumed by every radio before the next. No
    /// progress watermark. Then b publishes a timed setting, effective at
    /// `at` (relative to the first frame's start), that turns it off.
    /// Returns (late publications, history evictions).
    fn forgotten_setting(link_budget: bool, requests: u64, at: u64) -> (u64, u64) {
        let air = if link_budget {
            Ieee802154AirBus::with_link_budget(6.0)
        } else {
            Ieee802154AirBus::new()
        };
        let ids: Vec<usize> = (0..3).map(|_| air.register().unwrap()).collect();
        let [a, b, c] = ids[..] else { unreachable!() };
        let mut fb = node(ext(2));
        air.set_filter_at(b, &fb, 0);
        air.set_filter(c, &node(ext(3)));
        if link_budget {
            set_test_radio_phy(&air, &ids);
            for (from, to) in [(a, b), (b, a), (a, c), (c, a)] {
                air.set_path_loss(from, to, 60).unwrap();
            }
        }
        let start = 1_000_000;
        for i in 0..requests {
            let dst = if i == 0 { ext(2) } else { ext(3) };
            let end = air.transmit(
                a,
                0x0B,
                unicast(dst, ext(1), i as u8, true),
                start + i * 10_000_000,
            );
            let ack_end = end + TURNAROUND_NS + airtime_ns(5);
            for id in [a, b, c] {
                air.take_received(id, 0, ack_end);
            }
        }
        // With no watermark, revisable requests pin their data until the
        // bounded frame queue fills; any forced loss is reported.
        assert_eq!(air.pending_evictions() > 0, requests >= AIR_DEPTH as u64);
        assert_eq!(air.late_publications(), 0, "in-order run");
        fb.listening = false;
        air.set_filter_at(b, &fb, start + at);
        (air.late_publications(), air.history_evictions())
    }

    #[test]
    fn a_late_setting_on_a_depth_forgotten_ack_decision_is_reported() {
        let first_end = airtime_ns(unicast(ext(2), ext(1), 0, true).len());
        for link_budget in [false, true] {
            // b's ACK to the first frame is retained: revising it is
            // attempted, and the ACK it cannot withdraw is reported.
            let retained = AIR_DEPTH as u64;
            let (late, history) = forgotten_setting(link_budget, retained, 10_000);
            assert!(late > 0);
            assert_eq!(history, 0);
            // One request more forgets that decision beyond the depth: the
            // setting cannot revise it, and that is reported too.
            let forgotten = retained + 1;
            let (late, history) = forgotten_setting(link_budget, forgotten, 10_000);
            assert!(late > 0);
            assert_eq!(history, 0);
            // Negative control: a setting after every request ended.
            assert_eq!(
                forgotten_setting(
                    link_budget,
                    forgotten,
                    (forgotten - 1) * 10_000_000 + first_end
                ),
                (0, 0)
            );
        }
    }

    /// a -> b frame F without an ACK request; optionally b decides on it
    /// first. Then c publishes an equal-power frame overlapping F at b.
    /// Returns (F decoded at b, late publications).
    fn interferer_after_decode(decide_first: bool) -> (usize, u64) {
        let air = Ieee802154AirBus::with_link_budget(6.0);
        let ids: Vec<usize> = (0..3).map(|_| air.register().unwrap()).collect();
        let [a, b, c] = ids[..] else { unreachable!() };
        for (id, addr) in ids.iter().zip(1..) {
            air.set_filter(*id, &node(ext(addr)));
        }
        set_test_radio_phy(&air, &ids);
        for (from, to) in [(a, b), (c, b)] {
            air.set_path_loss(from, to, 60).unwrap();
        }
        let start = 10_000_000;
        let end = air.transmit(a, 0x0B, unicast(ext(2), ext(1), 1, false), start);
        let mut decoded = 0;
        if decide_first {
            decoded += air.take_received(b, 0, end).len();
        }
        air.transmit(c, 0x0B, unicast(ext(9), ext(3), 2, false), start + 100_000);
        decoded += air
            .take_received(b, 0, end + MAX_PPDU_NS)
            .iter()
            .filter(|f| f.source == a)
            .count();
        (decoded, air.late_publications())
    }

    #[test]
    fn a_late_interferer_over_an_already_decided_frame_is_reported() {
        // Negative control: published before b decides, the interferer
        // masks F and nothing is late.
        assert_eq!(interferer_after_decode(false), (0, 0));
        // b already decoded F without it: the decode cannot be undone, and
        // the invalidated observation is reported.
        assert_eq!(interferer_after_decode(true), (1, 1));
    }

    #[test]
    fn a_late_setting_that_creates_an_ack_after_the_sender_timed_out_is_reported() {
        let start = 1_000_000;
        // Negative control: nobody observed the ACK slot yet.
        assert_eq!(late_setting(false, true, start - 50_000, false), [1, 1, 0]);
        // a already took everything up to the ACK end and saw no ACK: the
        // ACK created now arrives late, and that is reported.
        assert_eq!(late_setting(false, true, start - 50_000, true), [1, 1, 1]);
    }

    #[derive(Clone, Copy, Debug)]
    enum Probe {
        Cca,
        Carrier,
        Rssi,
    }

    /// b probes channel 0x0B at 10 ms (CCA: the window that ends there) and
    /// finds it idle. Then a (or b itself) publishes a frame on `channel`
    /// from `start`. With a link budget a reaches b only if `audible`.
    /// Returns (late publications, whether the same probe now differs).
    fn late_after_probe(
        probe: Probe,
        link_budget: bool,
        own: bool,
        channel: u32,
        start: u64,
        audible: bool,
    ) -> (u64, bool) {
        let t = 10_000_000;
        let air = if link_budget {
            Ieee802154AirBus::with_link_budget(6.0)
        } else {
            Ieee802154AirBus::new()
        };
        let (a, b) = (air.register().unwrap(), air.register().unwrap());
        if link_budget {
            set_test_radio_phy(&air, &[a, b]);
            if audible {
                air.set_path_loss(a, b, 60).unwrap();
            }
        }
        let busy = |air: &Ieee802154AirBus| match probe {
            Probe::Cca => air.cca_busy(b, 0x0B, t - CCA_NS, t),
            Probe::Carrier => air.on_air(b, 0x0B, t).is_some(),
            Probe::Rssi => air.on_air_rssi_dbm(b, 0x0B, t).is_some(),
        };
        assert!(!busy(&air));
        let source = if own { b } else { a };
        air.transmit(source, channel, unicast(ext(2), ext(1), 1, false), start);
        let late = air.late_publications();
        (late, busy(&air))
    }

    #[test]
    fn a_late_frame_over_an_observed_carrier_rssi_or_cca_window_is_reported() {
        let air_ns = airtime_ns(unicast(ext(2), ext(1), 1, false).len());
        let t = 10_000_000;
        for link_budget in [false, true] {
            let probes: &[Probe] = if link_budget {
                &[Probe::Cca, Probe::Carrier, Probe::Rssi]
            } else {
                // Ideal air has no RSSI level; the radio uses the carrier.
                &[Probe::Cca, Probe::Carrier]
            };
            for &probe in probes {
                let (from, to) = match probe {
                    Probe::Cca => (t - CCA_NS, t),
                    Probe::Carrier | Probe::Rssi => (t, t + 1),
                };
                let case = format!("{probe:?} link budget {link_budget}");
                // Over the first or the last ns of the observed window: the
                // idle result is invalid, and that is reported.
                for start in [from + 1 - air_ns, to - 1] {
                    let got = late_after_probe(probe, link_budget, false, 0x0B, start, true);
                    assert_eq!(got, (1, true), "{case} start {start}");
                }
                // Negative controls: ends at the window start, starts at its
                // end (half-open), another channel, the observer's own frame.
                for (own, channel, start) in [
                    (false, 0x0B, from - air_ns),
                    (false, 0x0B, to),
                    (false, 0x0C, to - 1),
                    (true, 0x0B, to - 1),
                ] {
                    let got = late_after_probe(probe, link_budget, own, channel, start, true);
                    assert_eq!(
                        got,
                        (0, false),
                        "{case} own {own} ch {channel} start {start}"
                    );
                }
                if link_budget {
                    // A source the observer cannot hear changes nothing.
                    let got = late_after_probe(probe, true, false, 0x0B, to - 1, false);
                    assert_eq!(got, (0, false), "{case} inaudible");
                }
            }
        }
    }

    #[test]
    fn observation_records_are_bounded_and_settled_by_the_watermark() {
        let frame = || unicast(ext(9), ext(1), 1, false);
        let air_ns = airtime_ns(frame().len());
        // Base time leaves room for a frame that ends at the first poll.
        let base = 2 * air_ns;
        // Polls further apart than one frame: each is its own record.
        let polls = MAX_OBSERVATIONS as u64 + 44;
        let poll_at = |i: u64| base + i * 2 * air_ns;
        let polled = || {
            let air = Ieee802154AirBus::new();
            let (a, b) = (air.register().unwrap(), air.register().unwrap());
            for i in 0..polls {
                assert!(air.on_air(b, 0x0B, poll_at(i)).is_none());
                // A repeated poll of the same instant merges.
                assert!(air.on_air(b, 0x0B, poll_at(i)).is_none());
            }
            assert_eq!(
                air.inner.lock().unwrap().observations.len(),
                MAX_OBSERVATIONS
            );
            (air, a)
        };
        // A frame over only the first poll, whose record was dropped beyond
        // the depth, is still reported (conservatively, by span).
        let (air, a) = polled();
        air.transmit(a, 0x0B, frame(), base + 1 - air_ns);
        assert_eq!(air.late_publications(), 1);
        // Negative control: the same frame, ending at the first poll.
        let (air, a) = polled();
        air.transmit(a, 0x0B, frame(), base - air_ns);
        assert_eq!(air.late_publications(), 0);
        // Declared progress past every poll settles the records; a frame
        // from the watermark on is in order.
        let (air, a) = polled();
        let settled = poll_at(polls - 1) + 1;
        air.set_progress_watermark(settled);
        {
            let inner = air.inner.lock().unwrap();
            assert!(inner.observations.is_empty());
            assert_eq!(inner.observations_forgotten, None);
        }
        air.transmit(a, 0x0B, frame(), settled);
        assert_eq!(air.late_publications(), 0);
    }

    /// a -> b frame F without an ACK request; b's timed settings from 0
    /// have `listening = before`. `first`: Some(true) b consumes F with its
    /// receive decision first, Some(false) b consumes F without one, None
    /// b consumes F with its decision after the setting. Then b publishes
    /// `listening = after` effective at `at`. Returns (whether b heard F,
    /// late publications).
    fn setting_after_reception(
        before: bool,
        after: bool,
        at: u64,
        first: Option<bool>,
    ) -> (Option<bool>, u64) {
        let air = Ieee802154AirBus::new();
        let (a, b) = (air.register().unwrap(), air.register().unwrap());
        let mut f = node(ext(2));
        f.listening = before;
        air.set_filter_at(b, &f, 0);
        let end = air.transmit(a, 0x0B, unicast(ext(2), ext(1), 1, false), 1_000_000);
        let heard = |air: &Ieee802154AirBus| {
            let rx = air.take_received_heard(b, 0, end);
            assert_eq!(rx.len(), 1);
            rx[0].1
        };
        let mut result = None;
        match first {
            Some(true) => result = Some(heard(&air)),
            Some(false) => assert_eq!(air.take_received(b, 0, end).len(), 1),
            None => {}
        }
        f.listening = after;
        air.set_filter_at(b, &f, at);
        if first.is_none() {
            result = Some(heard(&air));
        }
        (result, air.late_publications())
    }

    #[test]
    fn a_late_setting_over_a_consumed_reception_is_reported() {
        let start = 1_000_000;
        let end = start + airtime_ns(unicast(ext(2), ext(1), 1, false).len());
        let during = start + 10_000;
        let before_first_bit = start - 50_000;
        // Negative control: the same settings published again.
        assert_eq!(
            setting_after_reception(true, true, during, Some(true)),
            (Some(true), 0)
        );
        // Accepted, then b's settings say it left during the frame: the RX
        // FIFO already holds F, and that is reported.
        assert_eq!(
            setting_after_reception(true, false, during, Some(true)),
            (Some(true), 1)
        );
        // Rejected, then b's settings say it listened throughout: F was
        // already dropped, and that is reported.
        assert_eq!(
            setting_after_reception(false, true, before_first_bit, Some(true)),
            (Some(false), 1)
        );
        // Negative control: a setting from the last bit on.
        assert_eq!(
            setting_after_reception(true, false, end, Some(true)),
            (Some(true), 0)
        );
        // Negative controls: published before consumption, the decision
        // follows the setting in both directions and nothing is late.
        assert_eq!(
            setting_after_reception(true, false, during, None),
            (Some(false), 0)
        );
        assert_eq!(
            setting_after_reception(false, true, before_first_bit, None),
            (Some(true), 0)
        );
        // Negative control: consumption without a receive decision.
        assert_eq!(
            setting_after_reception(true, false, during, Some(false)),
            (None, 0)
        );
    }
}
