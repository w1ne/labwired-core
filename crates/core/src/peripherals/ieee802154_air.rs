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
//!   makes that decision for every registered receiver when the frame is
//!   pushed, from the receiver's [`RxFilter`], and queues the 5-byte ACK
//!   from that receiver 12 symbols (192 µs) after the frame ends
//!   (IEEE 802.15.4-2006 §7.5.6.4.2 aTurnaroundTime). Deciding at push time
//!   keeps the ACK on time no matter how far apart the nodes' simulated
//!   clocks are within their lockstep window.
//! * **Frame filtering** ([`filter`]): SWRU319C §23.9.5.1, length, reserved
//!   FCF bits, frame version, address modes, destination PAN/short/extended
//!   address and the per-frame-type rules.
//!
//! ## Idealised
//!
//! * Lossless and collision-free by default: no path loss, range, dynamic
//!   interference or capture. Optional predeclared channel blackout windows
//!   deterministically suppress overlapping frames and their automatic ACKs.
//!   Outside those windows, two overlapping transmissions are both delivered. Every node hears
//!   every other node (the Renode `cc2538_rpl-udp` topology puts the two
//!   clients out of each other's range; here they hear each other too).
//! * The ACK decision uses the receiver's filter settings at push time, not
//!   at the frame's end, and the acknowledging radio's own FSM does not show
//!   the ACK transmission.
//! * `MODIFY_FT_FILTER`, source matching and AUTOPEND are not modelled; the
//!   ACK frame-pending bit is `FRMCTRL1.PENDING_OR` only.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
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
}

impl PendingFrame {
    fn new(frame: AirFrame, nodes: usize, audience: Option<Vec<usize>>) -> Self {
        let slots = audience.as_ref().map_or(nodes, Vec::len);
        let mut pending = Self {
            frame,
            seen: vec![0; slots.div_ceil(64)],
            seen_count: 0,
            audience,
        };
        if pending.audience.is_none() {
            pending.mark_seen(pending.frame.source);
        }
        pending
    }

    fn fully_seen(&self, nodes: usize) -> bool {
        self.seen_count >= self.audience.as_ref().map_or(nodes, Vec::len)
    }

    /// Legacy mode permits late registrations; snapshot mode requires membership.
    fn mark_seen(&mut self, node: usize) -> bool {
        let slot = if let Some(audience) = &self.audience {
            let Ok(slot) = audience.binary_search(&node) else {
                return false;
            };
            slot
        } else {
            node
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

#[derive(Debug, Default)]
struct Air {
    nodes: Vec<RxFilter>,
    snapshot_listeners: bool,
    listeners: BTreeMap<u32, BTreeSet<usize>>,
    frames: VecDeque<PendingFrame>,
    // Sorted endpoint IDs preserve the old ACK insertion order. Radios that
    // cannot ACK do not participate in this per-channel candidate scan.
    ack_candidates: BTreeMap<u32, BTreeSet<usize>>,
    pending_evictions: u64,
    interference_windows: BTreeMap<u32, Vec<(u64, u64)>>,
    interference_window_count: usize,
    interference_drops: u64,
    next_seq: u64,
    history: VecDeque<AirFrame>,
}

impl Air {
    fn push(&mut self, source: usize, channel: u32, mpdu: Vec<u8>, start_ns: u64) -> AirFrame {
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
            self.interference_drops += 1;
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
        let audience = self.snapshot_listeners.then(|| {
            self.listeners
                .get(&channel)
                .into_iter()
                .flat_map(|ids| ids.iter().copied())
                .filter(|&id| id != source)
                .collect()
        });
        self.frames
            .push_back(PendingFrame::new(frame.clone(), self.nodes.len(), audience));
        while self.frames.len() > AIR_DEPTH {
            if let Some(old) = self.frames.pop_front() {
                if self.snapshot_listeners || !old.fully_seen(self.nodes.len()) {
                    self.pending_evictions += 1;
                }
            }
        }
        self.history.push_back(frame.clone());
        while self.history.len() > TX_HISTORY_CAP {
            self.history.pop_front();
        }
        frame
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
    /// Receiver changes after a push do not revise that frame's audience; in
    /// particular, generated ACK audiences are captured at data push time.
    /// This mode must not be used to claim native asynchronous RX fidelity.
    /// The default constructor retains the native integration's legacy mode.
    pub fn with_listening_snapshot() -> Self {
        Self {
            inner: Arc::new(Mutex::new(Air {
                snapshot_listeners: true,
                ..Air::default()
            })),
        }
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

    /// Total frames (including ACKs) suppressed by the declared windows.
    pub fn interference_drops(&self) -> u64 {
        self.inner
            .lock()
            .map(|air| air.interference_drops)
            .unwrap_or_default()
    }

    /// Add a radio; returns its index, or `None` past [`MAX_NODES`].
    pub fn register(&self) -> Option<usize> {
        let mut air = self.inner.lock().ok()?;
        if air.nodes.len() >= MAX_NODES {
            return None;
        }
        air.nodes.push(RxFilter::default());
        Some(air.nodes.len() - 1)
    }

    /// Number of registered endpoints (including inactive receivers).
    pub fn registered_count(&self) -> usize {
        self.inner
            .lock()
            .map(|air| air.nodes.len())
            .unwrap_or_default()
    }

    /// Publish a radio's current receive settings (used for the AUTOACK
    /// decision on frames pushed later).
    pub fn set_filter(&self, node: usize, f: &RxFilter) {
        if let Ok(mut air) = self.inner.lock() {
            let Some(old) = air.nodes.get(node) else {
                return;
            };
            if old == f {
                return;
            }
            let old_channel = old.channel;
            let old_listening = old.listening;
            let old_eligible = old.listening && old.frame_filter && old.autoack;
            let new_eligible = f.listening && f.frame_filter && f.autoack;
            if air.snapshot_listeners {
                if old_listening && (!f.listening || old_channel != f.channel) {
                    if let Some(listeners) = air.listeners.get_mut(&old_channel) {
                        listeners.remove(&node);
                        if listeners.is_empty() {
                            air.listeners.remove(&old_channel);
                        }
                    }
                }
                if f.listening && (!old_listening || old_channel != f.channel) {
                    air.listeners.entry(f.channel).or_default().insert(node);
                }
            }
            if old_eligible && (!new_eligible || old_channel != f.channel) {
                if let Some(candidates) = air.ack_candidates.get_mut(&old_channel) {
                    candidates.remove(&node);
                    if candidates.is_empty() {
                        air.ack_candidates.remove(&old_channel);
                    }
                }
            }
            if new_eligible && (!old_eligible || old_channel != f.channel) {
                air.ack_candidates
                    .entry(f.channel)
                    .or_default()
                    .insert(node);
            }
            air.nodes[node] = f.clone();
        }
    }

    /// Put `mpdu` (FCS included) on `channel` from `node`, its first bit at
    /// `start_ns`. Every other listening radio on the channel whose filter
    /// accepts it with AUTOACK answers with an ACK 192 µs after it ends.
    /// Returns the frame's end time.
    pub fn transmit(&self, node: usize, channel: u32, mpdu: Vec<u8>, start_ns: u64) -> u64 {
        let Ok(mut air) = self.inner.lock() else {
            return start_ns + airtime_ns(mpdu.len());
        };
        if node >= air.nodes.len() {
            return start_ns + airtime_ns(mpdu.len());
        }
        if air.snapshot_listeners {
            let nodes = air.nodes.len();
            // Reclaim at the caller's data-transmission time, never at the
            // speculative future start of an automatically generated ACK.
            air.frames
                .retain(|pending| !pending.fully_seen(nodes) || pending.frame.end_ns > start_ns);
        }
        let acks: Vec<(usize, bool)> = if mpdu.first().is_some_and(|byte| byte & 0x20 != 0) {
            air.ack_candidates
                .get(&channel)
                .into_iter()
                .flat_map(|ids| ids.iter().copied())
                .filter(|&i| i != node && filter(&air.nodes[i], &mpdu).ack)
                .map(|i| (i, air.nodes[i].ack_pending))
                .collect()
        } else {
            Vec::new()
        };
        let seqno = mpdu.get(2).copied().unwrap_or(0);
        let frame = air.push(node, channel, mpdu, start_ns);
        // A frame blocked by a declared fault cannot produce a hardware ACK.
        if frame.dropped_by_interference {
            return frame.end_ns;
        }
        for (acker, pending) in acks {
            let mut ack = vec![0x02, 0x00, seqno];
            if pending {
                ack[0] |= 1 << 4;
            }
            let c = fcs(&ack);
            ack.extend_from_slice(&c.to_le_bytes());
            air.push(acker, channel, ack, frame.end_ns + TURNAROUND_NS);
        }
        frame.end_ns
    }

    /// Frames for `node` that ended by `now_ns`, oldest end first, each
    /// returned once. Frames that started before `listen_since_ns` (the
    /// radio was not yet listening) are consumed without being returned.
    pub fn take_received(&self, node: usize, listen_since_ns: u64, now_ns: u64) -> Vec<AirFrame> {
        let Ok(mut air) = self.inner.lock() else {
            return Vec::new();
        };
        let nodes = air.nodes.len();
        if node >= nodes {
            return Vec::new();
        }
        let mut out = Vec::new();
        for pending in air.frames.iter_mut() {
            if pending.frame.end_ns > now_ns || !pending.mark_seen(node) {
                continue;
            }
            if !pending.frame.dropped_by_interference && pending.frame.start_ns >= listen_since_ns {
                out.push(pending.frame.clone());
            }
        }
        let snapshot = air.snapshot_listeners;
        air.frames.retain(|pending| {
            !pending.fully_seen(nodes) || (snapshot && pending.frame.end_ns > now_ns)
        });
        out.sort_by_key(|f| (f.end_ns, f.seq));
        out
    }

    /// The first frame from another radio on `channel` that is on the air
    /// at `now_ns`, as `(start_ns, end_ns)`.
    pub fn on_air(&self, node: usize, channel: u32, now_ns: u64) -> Option<(u64, u64)> {
        let air = self.inner.lock().ok()?;
        air.frames
            .iter()
            .map(|pending| &pending.frame)
            .filter(|f| f.source != node && f.channel == channel)
            .find(|f| f.start_ns <= now_ns && now_ns < f.end_ns)
            .map(|f| (f.start_ns, f.end_ns))
    }

    /// Number of bounded air-buffer evictions while at least one endpoint
    /// had not consumed the frame. A nonzero value is a fidelity warning,
    /// not a modeled RF loss. Callers must not use it as packet-loss evidence.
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
}
