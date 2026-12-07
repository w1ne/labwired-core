// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT
// Synthetic packet-level replay; imports the production medium and scheduler unchanged.
#![allow(dead_code)]
#[path = "../../crates/core/src/peripherals/ieee802154_air.rs"]
mod air;
#[path = "../../crates/core/src/sched/event_scheduler.rs"]
mod event_scheduler;
include!(env!("LABWIRED_REPLAY_FAST_HASHER"));

use air::{
    airtime_ns, fcs, filter, AirFrame, CsmaCa, Ieee802154AirBus, RadioPhy, RxFilter, CCA_NS,
    TURNAROUND_NS,
};
use event_scheduler::{EventScheduler, ScheduledEvent, SUBSYSTEM_PERIPHERAL_IDX};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::time::Instant;

const SECOND: u64 = 1_000_000_000;
const CHANNEL: u32 = 11;
const PAN: u16 = 0xABCD;
const DATA_LEN: usize = 39;
const ACK_GUARD_NS: u64 = 16_000;
const BINS: usize = 60;
const TX: u32 = 0;
const RETRY: u32 = 1;
const COMPLETE: u32 = 2;
const RETRY_COMPLETE: u32 = 3;
const CCA: u32 = 4;

#[derive(Clone, Copy)]
struct Config {
    key: &'static str,
    sensors: usize,
    routers: usize,
    duration_ns: u64,
    period_ns: u64,
    fault_start_ns: u64,
    fault_end_ns: u64,
    affected_cells: usize,
    max_retries: u8,
    retry_delay_ns: u64,
}
impl Config {
    fn full(key: &'static str) -> Self {
        let gap = 300 * SECOND / 2400;
        Self {
            key,
            sensors: 60_000,
            routers: 25,
            duration_ns: 36_000 * SECOND,
            period_ns: 300 * SECOND,
            fault_start_ns: 7200 * SECOND,
            fault_end_ns: 10_800 * SECOND,
            affected_cells: if key == "healthy" { 0 } else { 5 },
            max_retries: u8::from(key == "retry"),
            retry_delay_ns: 3600 * SECOND + gap / 2,
        }
    }
}

#[derive(Default, Clone, Serialize, PartialEq, Eq, Debug)]
struct Counts {
    generated: u64,
    delivered_unique: u64,
    attempts: u64,
    interference_drops: u64,
    recovered: u64,
    acknowledged: u64,
    duplicate_deliveries: u64,
}
/// Opt-in RF medium. Every value is a caller input with stated provenance;
/// the replay supplies no default calibration.
#[derive(Deserialize, Clone, Debug)]
#[serde(deny_unknown_fields)]
struct RfConfig {
    provenance: String,
    capture_margin_db: f64,
    sensor_radio: RadioPhy,
    router_radio: RadioPhy,
    /// IEEE 802.15.4 2.4-GHz channel (11..=26) of each cell.
    cell_channels: Vec<u32>,
    /// Sensor <-> own router, both directions.
    intra_cell_loss_db: i16,
    /// Between two sensors of one cell; `null` makes them hidden terminals.
    sensor_to_sensor_loss_db: Option<i16>,
    /// `[from cell][to cell]` loss between any radios of two cells; `null`
    /// is no coupling. The diagonal must be `null`.
    inter_cell_loss_db: Vec<Vec<Option<i16>>>,
    /// Unslotted CSMA-CA before every data frame; `null` sends at the slot.
    csma: Option<CsmaCa>,
    /// Seeds the deterministic backoff draws.
    seed: u64,
}
impl RfConfig {
    fn validate(&self, routers: usize) -> Result<(), String> {
        let loss_ok = |l: i16| l >= 0;
        if self.provenance.trim().is_empty() {
            return Err("rf config needs a provenance statement".into());
        }
        if !(self.capture_margin_db.is_finite() && self.capture_margin_db >= 0.0) {
            return Err("capture_margin_db must be finite and non-negative".into());
        }
        if self.cell_channels.len() != routers
            || self.cell_channels.iter().any(|ch| !(11..=26).contains(ch))
        {
            return Err(format!("cell_channels needs {routers} channels in 11..=26"));
        }
        if !loss_ok(self.intra_cell_loss_db)
            || self.sensor_to_sensor_loss_db.is_some_and(|l| !loss_ok(l))
        {
            return Err("path loss must be non-negative".into());
        }
        if self.inter_cell_loss_db.len() != routers
            || self.inter_cell_loss_db.iter().enumerate().any(|(a, row)| {
                row.len() != routers
                    || row[a].is_some()
                    || row.iter().flatten().any(|&l| !loss_ok(l))
            })
        {
            return Err(format!(
                "inter_cell_loss_db must be {routers}x{routers}, non-negative, null diagonal"
            ));
        }
        if let Some(csma) = self.csma {
            csma.validate()?;
        }
        Ok(())
    }
    fn declare_path_loss(&self, air: &Ieee802154AirBus, routers: usize) {
        for cell in 0..routers {
            let (s, r) = (sensor_group(cell), router_group(cell));
            air.set_group_path_loss(s, r, self.intra_cell_loss_db)
                .unwrap();
            air.set_group_path_loss(r, s, self.intra_cell_loss_db)
                .unwrap();
            if let Some(loss) = self.sensor_to_sensor_loss_db {
                air.set_group_path_loss(s, s, loss).unwrap();
            }
            for (other, loss) in self.inter_cell_loss_db[cell].iter().enumerate() {
                let Some(loss) = *loss else { continue };
                for from in [sensor_group(cell), router_group(cell)] {
                    for to in [sensor_group(other), router_group(other)] {
                        air.set_group_path_loss(from, to, loss).unwrap();
                    }
                }
            }
        }
    }
}
fn sensor_group(cell: usize) -> u32 {
    2 * cell as u32
}
fn router_group(cell: usize) -> u32 {
    2 * cell as u32 + 1
}
/// SplitMix64 of the backoff identity: deterministic and order-independent.
fn mac_random(seed: u64, sensor: usize, round: u32, retry: bool, nb: u8) -> u64 {
    let mut z = seed
        ^ ((sensor as u64) << 32)
        ^ (u64::from(round) << 8)
        ^ (u64::from(retry) << 7)
        ^ u64::from(nb);
    z = z.wrapping_add(0x9E3779B97F4A7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58476D1CE4E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D049BB133111EB);
    z ^ (z >> 31)
}
#[derive(Default, Clone, Serialize, PartialEq, Eq, Debug)]
struct RfCounts {
    cca_attempts: u64,
    cca_busy: u64,
    channel_access_failures: u64,
    /// Lost samples whose deferred retry would end after the horizon.
    retries_beyond_horizon: u64,
    /// Medium-wide (frame, listening receiver) pairs not decoded, including
    /// other cells' frames that a router or awake sensor could not decode.
    medium_link_drops: u64,
}
#[derive(Clone, Copy)]
struct Access {
    nb: u8,
    retry: bool,
    slot_ns: u64,
}
#[derive(Default, Clone, Serialize, PartialEq, Eq, Debug)]
struct TimelineBin {
    start_s: u64,
    end_s: u64,
    #[serde(flatten)]
    counts: Counts,
}
#[derive(Default, Clone, Serialize, PartialEq, Eq, Debug)]
struct CellReport {
    id: usize,
    sensors: usize,
    #[serde(flatten)]
    counts: Counts,
}
struct Cell {
    air: Ieee802154AirBus,
    router: usize,
    router_filter: RxFilter,
    channel: u32,
    next_free_ns: u64,
}
struct InFlight {
    mpdu: Vec<u8>,
    started_ns: u64,
    created_ns: u64,
    round: u32,
    retry: bool,
}
struct Outcome {
    counts: Counts,
    rf: Option<RfCounts>,
    timeline: Vec<TimelineBin>,
    cells: Vec<CellReport>,
    total_latency_ns: u128,
    max_latency_ns: u64,
    recovered_latency_ns: u128,
    recovered_max_latency_ns: u64,
    pending_evictions: u64,
    registered_endpoints: usize,
    scheduler_high_water: u32,
    scheduler_past_clamps: u64,
    replay_digest: u64,
    wall_s: f64,
    peak_rss_kib: u64,
}

fn radio_filter(address: u64, channel: u32, listening: bool, autoack: bool) -> RxFilter {
    RxFilter {
        listening,
        channel,
        frame_filter: true,
        max_frame_version: 1,
        accept_types: 0x0F,
        autoack,
        pan_id: PAN,
        short_addr: 0xFFFF,
        ext_addr: address.to_le_bytes(),
        ..RxFilter::default()
    }
}
fn mpdu(sensor: usize, router: usize, round: u32, created_ns: u64) -> Vec<u8> {
    let fcf: u16 = 1 | (1 << 5) | (1 << 6) | (3 << 10) | (1 << 12) | (3 << 14);
    let mut b = Vec::with_capacity(DATA_LEN);
    b.extend_from_slice(&fcf.to_le_bytes());
    b.push(round as u8);
    b.extend_from_slice(&PAN.to_le_bytes());
    b.extend_from_slice(&(0xFFFF_0000u64 + router as u64).to_le_bytes());
    b.extend_from_slice(&(sensor as u64 + 1).to_le_bytes());
    let sample_id = ((sensor as u64) << 32) | round as u64;
    b.extend_from_slice(&sample_id.to_le_bytes());
    b.extend_from_slice(&created_ns.to_le_bytes());
    let crc = fcs(&b);
    b.extend_from_slice(&crc.to_le_bytes());
    assert_eq!(b.len(), DATA_LEN);
    b
}
fn crc_ok(bytes: &[u8]) -> bool {
    bytes.len() >= 2
        && fcs(&bytes[..bytes.len() - 2])
            == u16::from_le_bytes([bytes[bytes.len() - 2], bytes[bytes.len() - 1]])
}
fn matching_ack(f: &AirFrame, router: usize, channel: u32, sequence: u8, data_end_ns: u64) -> bool {
    f.source == router
        && f.channel == channel
        && f.start_ns == data_end_ns + TURNAROUND_NS
        && f.end_ns == data_end_ns + TURNAROUND_NS + airtime_ns(5)
        && f.mpdu.len() == 5
        && f.mpdu[0] & !0x10 == 2
        && f.mpdu[1] == 0
        && f.mpdu[2] == sequence
        && crc_ok(&f.mpdu)
}
fn schedule(s: &mut EventScheduler, at: u64, sensor: usize, round: u32, kind: u32) {
    assert!(sensor < 65_536 && round < 8_192 && kind < 8);
    s.schedule(
        at,
        SUBSYSTEM_PERIPHERAL_IDX,
        (round << 19) | ((sensor as u32) << 3) | kind,
    );
}
fn mark_unique(bits: &mut [u64], index: usize) -> bool {
    let mask = 1u64 << (index % 64);
    let old = bits[index / 64] & mask != 0;
    bits[index / 64] |= mask;
    !old
}
fn digest(hash: &mut u64, values: &[u64]) {
    // FNV-1a is a deterministic replay checksum, not a cryptographic provenance hash.
    for value in values {
        for byte in value.to_le_bytes() {
            *hash = (*hash ^ u64::from(byte)).wrapping_mul(0x100000001B3);
        }
    }
}
fn high_water_rss_kib() -> u64 {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| {
            s.lines()
                .find(|line| line.starts_with("VmHWM:"))
                .and_then(|line| line.split_whitespace().nth(1))
                .and_then(|value| value.parse().ok())
        })
        .unwrap_or(0)
}

fn run(c: Config, rf: Option<&RfConfig>) -> Outcome {
    let started = Instant::now();
    assert!(c.sensors > 0 && c.routers > 0 && c.sensors % c.routers == 0);
    assert!(c.duration_ns % c.period_ns == 0 && c.max_retries <= 1);
    if let Some(rf) = rf {
        rf.validate(c.routers).unwrap();
    }
    let population = c.sensors / c.routers;
    let rounds = (c.duration_ns / c.period_ns) as usize;
    let gap = c.period_ns / population as u64;
    let exchange_ns = airtime_ns(DATA_LEN) + TURNAROUND_NS + airtime_ns(5) + ACK_GUARD_NS;
    assert!(
        gap >= 2 * exchange_ns,
        "paired slots require nonoverlapping exchanges"
    );
    // RF mode: one shared medium, so cells interfere only through declared
    // group path loss. Ideal mode: one isolated medium per cell, unchanged.
    let shared = rf.map(|rf| {
        let air = Ieee802154AirBus::with_listening_snapshot();
        air.enable_link_budget(rf.capture_margin_db).unwrap();
        let mut blackout_channels = std::collections::BTreeSet::new();
        for cell in 0..c.affected_cells {
            blackout_channels.insert(rf.cell_channels[cell]);
        }
        for channel in blackout_channels {
            air.add_interference_window(channel, c.fault_start_ns, c.fault_end_ns)
                .unwrap();
        }
        rf.declare_path_loss(&air, c.routers);
        air
    });
    let mut cells: Vec<Cell> = (0..c.routers)
        .map(|id| {
            let channel = rf.map_or(CHANNEL, |rf| rf.cell_channels[id]);
            let air = match &shared {
                Some(air) => air.clone(),
                None => {
                    let air = Ieee802154AirBus::with_listening_snapshot();
                    if id < c.affected_cells {
                        air.add_interference_window(CHANNEL, c.fault_start_ns, c.fault_end_ns)
                            .unwrap();
                    }
                    air
                }
            };
            let router = air.register().unwrap();
            let router_filter = radio_filter(0xFFFF_0000 + id as u64, channel, true, true);
            air.set_filter(router, &router_filter);
            if let Some(rf) = rf {
                air.set_radio_phy(router, rf.router_radio).unwrap();
                air.set_radio_group(router, router_group(id)).unwrap();
            }
            Cell {
                air,
                router,
                router_filter,
                channel,
                next_free_ns: 0,
            }
        })
        .collect();
    let mut endpoints = Vec::with_capacity(c.sensors);
    let mut filters = Vec::with_capacity(c.sensors);
    for id in 0..c.sensors {
        let cell = &cells[id % c.routers];
        let endpoint = cell.air.register().unwrap();
        let f = radio_filter(id as u64 + 1, cell.channel, false, false);
        cell.air.set_filter(endpoint, &f);
        if let Some(rf) = rf {
            cell.air.set_radio_phy(endpoint, rf.sensor_radio).unwrap();
            cell.air
                .set_radio_group(endpoint, sensor_group(id % c.routers))
                .unwrap();
        }
        endpoints.push(endpoint);
        filters.push(f);
    }
    let csma = rf.and_then(|rf| rf.csma);
    // Longest retry transaction: every CSMA-CA backoff and CCA, then TX.
    let retry_span_ns = exchange_ns
        + csma.map_or(0, |csma| {
            (0..=csma.max_backoffs)
                .map(|nb| csma.backoff_ns(nb, u64::MAX) + CCA_NS)
                .sum::<u64>()
                + TURNAROUND_NS
        });
    let seed = rf.map_or(0, |rf| rf.seed);
    let mut s = EventScheduler::new();
    for id in 0..c.sensors {
        schedule(&mut s, (id / c.routers) as u64 * gap, id, 0, TX);
    }
    let mut in_flight: Vec<Option<InFlight>> = (0..c.sensors).map(|_| None).collect();
    let mut access: Vec<Option<Access>> = (0..c.sensors).map(|_| None).collect();
    let samples = c.sensors * rounds;
    let mut delivered = vec![0u64; samples.div_ceil(64)];
    let mut acknowledged = vec![0u64; samples.div_ceil(64)];
    let mut out = Outcome {
        counts: Counts::default(),
        rf: rf.map(|_| RfCounts::default()),
        timeline: (0..BINS)
            .map(|i| TimelineBin {
                start_s: i as u64 * c.duration_ns / BINS as u64 / SECOND,
                end_s: (i + 1) as u64 * c.duration_ns / BINS as u64 / SECOND,
                ..TimelineBin::default()
            })
            .collect(),
        cells: (0..c.routers)
            .map(|id| CellReport {
                id,
                sensors: population,
                ..CellReport::default()
            })
            .collect(),
        total_latency_ns: 0,
        max_latency_ns: 0,
        recovered_latency_ns: 0,
        recovered_max_latency_ns: 0,
        pending_evictions: 0,
        registered_endpoints: 0,
        scheduler_high_water: 0,
        scheduler_past_clamps: 0,
        replay_digest: 0xCBF29CE484222325,
        wall_s: 0.0,
        peak_rss_kib: 0,
    };
    let mut due: Vec<ScheduledEvent> = Vec::new();
    while let Some(now) = s.next_event_deadline() {
        assert!(
            now < c.duration_ns,
            "sample or retry extends beyond the declared horizon"
        );
        s.advance_to(now);
        s.drain_due_into(&mut due);
        for ev in &due {
            let kind = ev.event_token & 7;
            let id = ((ev.event_token >> 3) & 0xFFFF) as usize;
            let round = ev.event_token >> 19;
            let cell_id = id % c.routers;
            let bin = (now * BINS as u64 / c.duration_ns) as usize;
            let cell = &mut cells[cell_id];
            let created_ns = round as u64 * c.period_ns + (id / c.routers) as u64 * gap;
            // (first data bit, is retry) once the MAC may transmit.
            let mut send: Option<(u64, bool)> = None;
            if kind == TX || kind == RETRY {
                let retry = kind == RETRY;
                assert!(in_flight[id].is_none() && access[id].is_none());
                if !retry {
                    out.counts.generated += 1;
                    out.cells[cell_id].counts.generated += 1;
                    out.timeline[bin].counts.generated += 1;
                    if (round as usize + 1) < rounds {
                        schedule(&mut s, created_ns + c.period_ns, id, round + 1, TX);
                    }
                }
                match csma {
                    Some(csma) => {
                        let wait = csma.backoff_ns(0, mac_random(seed, id, round, retry, 0));
                        access[id] = Some(Access {
                            nb: 0,
                            retry,
                            slot_ns: now,
                        });
                        schedule(&mut s, now + wait + CCA_NS, id, round, CCA);
                        digest(
                            &mut out.replay_digest,
                            &[now, id as u64, round as u64, kind as u64, wait],
                        );
                    }
                    None => send = Some((now, retry)),
                }
            } else if kind == CCA {
                let csma = csma.expect("CCA events require CSMA-CA");
                let a = access[id].take().unwrap();
                let busy = cell
                    .air
                    .cca_busy(endpoints[id], cell.channel, now - CCA_NS, now);
                let rf_counts = out.rf.as_mut().unwrap();
                rf_counts.cca_attempts += 1;
                rf_counts.cca_busy += u64::from(busy);
                digest(
                    &mut out.replay_digest,
                    &[now, id as u64, round as u64, kind as u64, u64::from(busy)],
                );
                if !busy {
                    // RX-to-TX turnaround after an idle CCA (aTurnaroundTime).
                    send = Some((now + TURNAROUND_NS, a.retry));
                } else if a.nb >= csma.max_backoffs {
                    rf_counts.channel_access_failures += 1;
                    if !a.retry && c.max_retries > 0 {
                        let retry_at = a.slot_ns + c.retry_delay_ns;
                        assert!(retry_at > now);
                        if retry_at + retry_span_ns < c.duration_ns {
                            schedule(&mut s, retry_at, id, round, RETRY);
                        } else {
                            rf_counts.retries_beyond_horizon += 1;
                        }
                    }
                } else {
                    let nb = a.nb + 1;
                    let wait = csma.backoff_ns(nb, mac_random(seed, id, round, a.retry, nb));
                    access[id] = Some(Access { nb, ..a });
                    schedule(&mut s, now + wait + CCA_NS, id, round, CCA);
                }
            } else {
                let tx = in_flight[id].take().unwrap();
                assert_eq!(tx.round, round);
                assert_eq!(tx.retry, kind == RETRY_COMPLETE);
                let mut received = cell.air.take_received(cell.router, 0, now);
                if rf.is_some() {
                    // A shared medium also carries other cells' frames and
                    // ACKs; the router keeps what its frame filter accepts.
                    received.retain(|frame| {
                        frame.mpdu.len() == DATA_LEN
                            && filter(&cell.router_filter, &frame.mpdu).accepted
                            && crc_ok(&frame.mpdu)
                    });
                } else {
                    assert!(
                        received.len() <= 1,
                        "unexpected cross-transaction observation"
                    );
                }
                for frame in received {
                    let sample_id = u64::from_le_bytes(frame.mpdu[21..29].try_into().unwrap());
                    let sender = (sample_id >> 32) as usize;
                    let sender_round = sample_id as u32;
                    if rf.is_none() {
                        assert_eq!(frame.mpdu, tx.mpdu, "router observed a different sample");
                        assert_eq!(frame.source, endpoints[id]);
                        assert_eq!(frame.channel, CHANNEL);
                        assert!(
                            filter(&cell.router_filter, &frame.mpdu).accepted
                                && crc_ok(&frame.mpdu)
                        );
                        assert_eq!(sample_id, ((id as u64) << 32) | round as u64);
                    }
                    assert_eq!(sender % c.routers, cell_id, "frame from another cell");
                    assert_eq!(frame.source, endpoints[sender]);
                    // The sender's transaction is still open: completions
                    // follow the frame end, and this router drains first.
                    let (sender_created, sender_retry) = if sender == id {
                        (tx.created_ns, tx.retry)
                    } else {
                        let other = in_flight[sender]
                            .as_ref()
                            .expect("router frame without an open transaction");
                        assert_eq!(other.mpdu, frame.mpdu);
                        (other.created_ns, other.retry)
                    };
                    assert_eq!(
                        u64::from_le_bytes(frame.mpdu[29..37].try_into().unwrap()),
                        sender_created
                    );
                    let sample_index = sender_round as usize * c.sensors + sender;
                    let is_new = mark_unique(&mut delivered, sample_index);
                    if is_new {
                        let latency = frame.end_ns - sender_created;
                        let delivery_bin = (frame.end_ns * BINS as u64 / c.duration_ns) as usize;
                        out.counts.delivered_unique += 1;
                        out.cells[cell_id].counts.delivered_unique += 1;
                        out.timeline[delivery_bin].counts.delivered_unique += 1;
                        out.total_latency_ns += u128::from(latency);
                        out.max_latency_ns = out.max_latency_ns.max(latency);
                        if sender_retry {
                            out.counts.recovered += 1;
                            out.cells[cell_id].counts.recovered += 1;
                            out.timeline[delivery_bin].counts.recovered += 1;
                            out.recovered_latency_ns += u128::from(latency);
                            out.recovered_max_latency_ns =
                                out.recovered_max_latency_ns.max(latency);
                        }
                    } else {
                        out.counts.duplicate_deliveries += 1;
                        out.cells[cell_id].counts.duplicate_deliveries += 1;
                        out.timeline[bin].counts.duplicate_deliveries += 1;
                    }
                    digest(
                        &mut out.replay_digest,
                        &[frame.end_ns, sample_id, u64::from(is_new)],
                    );
                }
                // The retry decision belongs to the transmitter: only its matching
                // ACK at the explicit timeout controls retransmission. Router
                // delivery is a separate observation and is deduplicated above.
                let sample_index = round as usize * c.sensors + id;
                let ack_frames = cell.air.take_received(endpoints[id], tx.started_ns, now);
                let ack = ack_frames.iter().any(|frame| {
                    matching_ack(
                        frame,
                        cell.router,
                        cell.channel,
                        round as u8,
                        tx.started_ns + airtime_ns(DATA_LEN),
                    )
                });
                if rf.is_none() {
                    assert!(ack_frames.len() <= 1);
                }
                if ack {
                    if mark_unique(&mut acknowledged, sample_index) {
                        out.counts.acknowledged += 1;
                        out.cells[cell_id].counts.acknowledged += 1;
                        out.timeline[bin].counts.acknowledged += 1;
                    }
                } else if !tx.retry && c.max_retries > 0 {
                    let retry_at = tx.started_ns + c.retry_delay_ns;
                    assert!(retry_at > now);
                    match out.rf.as_mut() {
                        // RF losses can happen in the last hour too.
                        Some(rf_counts) if retry_at + retry_span_ns >= c.duration_ns => {
                            rf_counts.retries_beyond_horizon += 1;
                        }
                        _ => {
                            assert!(retry_at + exchange_ns < c.duration_ns);
                            schedule(&mut s, retry_at, id, round, RETRY);
                        }
                    }
                }
                if rf.is_some() {
                    // Frames still on the air when the sensor sleeps are lost to it.
                    cell.air.abandon_unfinished(endpoints[id], now);
                }
                filters[id].listening = false;
                cell.air.set_filter(endpoints[id], &filters[id]);
                digest(
                    &mut out.replay_digest,
                    &[now, id as u64, round as u64, u64::from(ack)],
                );
            }
            if let Some((start, retry)) = send {
                if rf.is_none() {
                    assert!(
                        start >= cell.next_free_ns,
                        "scenario allowed overlapping RF transactions"
                    );
                    cell.next_free_ns = start + exchange_ns;
                }
                filters[id].listening = true;
                cell.air.set_filter(endpoints[id], &filters[id]);
                let frame = mpdu(id, cell_id, round, created_ns);
                let before = cell.air.interference_drops();
                let data_end = cell
                    .air
                    .transmit(endpoints[id], cell.channel, frame.clone(), start);
                assert_eq!(data_end, start + airtime_ns(DATA_LEN));
                let drops = cell.air.interference_drops() - before;
                out.counts.attempts += 1;
                out.counts.interference_drops += drops;
                out.cells[cell_id].counts.attempts += 1;
                out.cells[cell_id].counts.interference_drops += drops;
                out.timeline[bin].counts.attempts += 1;
                out.timeline[bin].counts.interference_drops += drops;
                in_flight[id] = Some(InFlight {
                    mpdu: frame,
                    started_ns: start,
                    created_ns,
                    round,
                    retry,
                });
                schedule(
                    &mut s,
                    start + exchange_ns,
                    id,
                    round,
                    if retry { RETRY_COMPLETE } else { COMPLETE },
                );
                digest(
                    &mut out.replay_digest,
                    &[start, id as u64, round as u64, kind as u64, drops],
                );
            }
        }
    }
    assert!(in_flight.iter().all(Option::is_none));
    assert!(access.iter().all(Option::is_none));
    assert_eq!(out.counts.generated, samples as u64);
    assert!(out.counts.delivered_unique <= out.counts.generated);
    assert!(out.counts.acknowledged <= out.counts.delivered_unique);
    if rf.is_none() {
        assert!(out.counts.attempts >= out.counts.generated);
    }
    assert_eq!(
        delivered
            .iter()
            .map(|n| u64::from(n.count_ones()))
            .sum::<u64>(),
        out.counts.delivered_unique
    );
    match &shared {
        Some(air) => {
            out.pending_evictions = air.pending_evictions();
            out.registered_endpoints = air.registered_count();
            out.rf.as_mut().unwrap().medium_link_drops = air.link_drops();
        }
        None => {
            for cell in &cells {
                out.pending_evictions += cell.air.pending_evictions();
                out.registered_endpoints += cell.air.registered_count();
            }
        }
    }
    assert_eq!(
        out.pending_evictions, 0,
        "buffer eviction would invalidate RF loss claims"
    );
    assert_eq!(out.registered_endpoints, c.sensors + c.routers);
    assert_eq!(
        out.cells
            .iter()
            .map(|r| r.counts.delivered_unique)
            .sum::<u64>(),
        out.counts.delivered_unique
    );
    assert_eq!(
        out.timeline
            .iter()
            .map(|r| r.counts.delivered_unique)
            .sum::<u64>(),
        out.counts.delivered_unique
    );
    out.scheduler_high_water = s.stats().max_queued_events;
    out.scheduler_past_clamps = s.stats().past_schedule_clamps;
    assert_eq!(out.scheduler_past_clamps, 0);
    out.wall_s = started.elapsed().as_secs_f64();
    out.peak_rss_kib = high_water_rss_kib();
    out
}

fn full_oracle(c: Config, out: &Outcome) {
    // Independent arithmetic oracle. In this fixed scenario every cell has
    // equal population and slots; the outage covers exactly12 reporting rounds.
    let generated = c.sensors as u64 * (c.duration_ns / c.period_ns);
    let losses = c.affected_cells as u64
        * (c.sensors / c.routers) as u64
        * ((c.fault_end_ns - c.fault_start_ns) / c.period_ns);
    let retries = if c.max_retries == 1 { losses } else { 0 };
    assert_eq!(out.counts.generated, generated);
    assert_eq!(out.counts.attempts, generated + retries);
    assert_eq!(out.counts.delivered_unique, generated - losses + retries);
    assert_eq!(out.counts.acknowledged, generated - losses + retries);
    assert_eq!(out.counts.interference_drops, losses);
    assert_eq!(out.counts.recovered, retries);
    assert_eq!(out.counts.duplicate_deliveries, 0);
    assert_eq!(
        out.total_latency_ns,
        u128::from(generated - losses + retries) * u128::from(airtime_ns(DATA_LEN))
            + u128::from(retries) * u128::from(c.retry_delay_ns)
    );
}
fn report(c: Config, rf: Option<&RfConfig>, out: Outcome) -> Value {
    let mean_ms = if out.counts.delivered_unique == 0 {
        0.0
    } else {
        out.total_latency_ns as f64 / out.counts.delivered_unique as f64 / 1e6
    };
    let recovered_ms = if out.counts.recovered == 0 {
        0.0
    } else {
        out.recovered_latency_ns as f64 / out.counts.recovered as f64 / 1e6
    };
    let rf_counts = out.rf.clone();
    let mut value = serde_json::to_value(&out.counts).unwrap();
    let obj = value.as_object_mut().unwrap();
    obj.extend(json!({
        "schema_version": 1,
        "scenario": {
            "key": c.key, "sensors": c.sensors, "routers": c.routers,
            "duration_s": c.duration_ns / SECOND, "period_s": c.period_ns / SECOND,
            "independent_cells": true, "native_firmware": false,
            "fault": {"start_s": c.fault_start_ns / SECOND, "end_s": c.fault_end_ns / SECOND,
                "affected_cells": c.affected_cells},
            "retry": {"max_retries": c.max_retries, "delay_s": c.retry_delay_ns as f64 / SECOND as f64},
            "medium": "production Ieee802154AirBus with listening snapshot; ideal isolated cells; declared blackout",
            "schedule": "paired fixed slots; sensors asleep except own ACK window; no overlapping transmissions",
            "data_mpdu_bytes": DATA_LEN, "ack_mpdu_bytes": 5,
            "primary_slot_ms": c.period_ns as f64 / (c.sensors / c.routers) as f64 / 1e6
        },
        "mean_latency_ms": mean_ms, "max_latency_ms": out.max_latency_ns as f64 / 1e6,
        "recovered_mean_latency_ms": recovered_ms,
        "recovered_max_latency_ms": out.recovered_max_latency_ns as f64 / 1e6,
        "wall_s": out.wall_s, "peak_rss_kib": out.peak_rss_kib,
        "pending_evictions": out.pending_evictions, "registered_endpoints": out.registered_endpoints,
        "scheduler_high_water": out.scheduler_high_water,
        "scheduler_past_clamps": out.scheduler_past_clamps,
        "all_invariants_passed": true, "oracle": "independent closed-form equal-cell outage count and latency conservation",
        "replay_digest": format!("{:016x}", out.replay_digest),
        "timeline": out.timeline, "cells": out.cells,
        "provenance": {"core_revision": env!("LABWIRED_REPLAY_CORE_REVISION"),
            "air_sha256": env!("LABWIRED_REPLAY_AIR_SHA256"),
            "scheduler_sha256": env!("LABWIRED_REPLAY_SCHEDULER_SHA256"),
            "driver_sha256": env!("LABWIRED_REPLAY_DRIVER_SHA256")}
    }).as_object().unwrap().clone());
    // The ideal report stays byte-identical; RF runs add their inputs and outputs.
    if let (Some(rf), Some(counts)) = (rf, rf_counts) {
        let scenario = obj["scenario"].as_object_mut().unwrap();
        scenario.insert("independent_cells".into(), json!(false));
        scenario.insert("medium".into(), json!("production Ieee802154AirBus with listening snapshot and opt-in link budget; one shared medium for all cells; cross-cell coupling only through declared group path loss; declared blackout per affected cell channel"));
        scenario.insert("schedule".into(), json!(if rf.csma.is_some() {
            "paired fixed slots; unslotted CSMA-CA (backoff, 8-symbol CCA, 12-symbol turnaround) before every data frame; no MAC frame retries"
        } else {
            "paired fixed slots; data sent at the slot without CCA; no MAC frame retries"
        }));
        obj.insert("oracle".into(), json!("none for RF outcomes: they are model outputs of the supplied calibration; conservation invariants still checked"));
        obj.insert(
            "rf".into(),
            json!({
                "provenance": rf.provenance, "capture_margin_db": rf.capture_margin_db,
                "sensor_radio": rf.sensor_radio, "router_radio": rf.router_radio,
                "cell_channels": rf.cell_channels, "intra_cell_loss_db": rf.intra_cell_loss_db,
                "sensor_to_sensor_loss_db": rf.sensor_to_sensor_loss_db,
                "inter_cell_loss_db": rf.inter_cell_loss_db, "csma": rf.csma, "seed": rf.seed,
                "counts": counts,
            }),
        );
    }
    value
}
fn self_test() {
    assert_eq!(fcs(b"123456789"), 0x2189);
    let base = Config {
        key: "healthy",
        sensors: 1,
        routers: 1,
        duration_ns: 300 * SECOND,
        period_ns: 300 * SECOND,
        fault_start_ns: 0,
        fault_end_ns: 1,
        affected_cells: 0,
        max_retries: 0,
        retry_delay_ns: SECOND,
    };
    let healthy = run(base, None);
    assert_eq!(
        healthy.counts,
        Counts {
            generated: 1,
            delivered_unique: 1,
            attempts: 1,
            acknowledged: 1,
            ..Counts::default()
        }
    );
    let data_end = airtime_ns(DATA_LEN);
    let lost_ack = Config {
        key: "ack-only-loss",
        fault_start_ns: data_end + TURNAROUND_NS,
        fault_end_ns: data_end + TURNAROUND_NS + airtime_ns(5),
        affected_cells: 1,
        max_retries: 1,
        ..base
    };
    let ack_retry = run(lost_ack, None);
    assert_eq!(
        ack_retry.counts,
        Counts {
            generated: 1,
            delivered_unique: 1,
            attempts: 2,
            interference_drops: 1,
            recovered: 0,
            acknowledged: 1,
            duplicate_deliveries: 1
        }
    );
    let lost_data = Config {
        key: "data-loss",
        fault_start_ns: 0,
        fault_end_ns: SECOND / 2,
        affected_cells: 1,
        max_retries: 1,
        ..base
    };
    let data_retry = run(lost_data, None);
    assert_eq!(
        data_retry.counts,
        Counts {
            generated: 1,
            delivered_unique: 1,
            attempts: 2,
            interference_drops: 1,
            recovered: 1,
            acknowledged: 1,
            duplicate_deliveries: 0
        }
    );
    assert_eq!(data_retry.max_latency_ns, SECOND + data_end);
    // Replayed protocol evidence must be identical; timing and RSS are host observations.
    let replay = run(lost_data, None);
    assert_eq!(data_retry.counts, replay.counts);
    assert_eq!(data_retry.timeline, replay.timeline);
    assert_eq!(data_retry.replay_digest, replay.replay_digest);
    let rf = rf_self_test();
    println!(
        "{}",
        json!({"self_tests_passed":4 + rf,"ack_only_loss_retry_deduplicated":true,
        "data_loss_recovery":true,"deterministic_replay":true,"rf_checks_passed":rf})
    );
}
/// Illustrative two-cell geometry for mechanism checks. It is not a
/// measurement of any CowManager deployment or board.
fn two_cell_rf(inter_cell: Option<i16>, channels: [u32; 2], csma: Option<CsmaCa>) -> RfConfig {
    let radio = RadioPhy {
        tx_power_dbm: 0,
        sensitivity_dbm: -97,
        cca_threshold_dbm: -81,
    };
    RfConfig {
        provenance: "self-test fixture; not measured".into(),
        capture_margin_db: 6.0,
        sensor_radio: radio,
        router_radio: radio,
        cell_channels: channels.to_vec(),
        intra_cell_loss_db: 60,
        sensor_to_sensor_loss_db: Some(60),
        inter_cell_loss_db: vec![vec![None, inter_cell], vec![inter_cell, None]],
        csma,
        seed: 1,
    }
}
fn rf_self_test() -> u32 {
    // Two cells, two sensors each, two rounds. Sensors 0 and 1 (and 2 and
    // 3) share a slot in different cells, so coupled cells overlap in time.
    let base = Config {
        key: "rf-self-test",
        sensors: 4,
        routers: 2,
        duration_ns: 600 * SECOND,
        period_ns: 300 * SECOND,
        fault_start_ns: 0,
        fault_end_ns: 1,
        affected_cells: 0,
        max_retries: 0,
        retry_delay_ns: SECOND,
    };
    let ideal = run(base, None);
    assert_eq!(ideal.counts.delivered_unique, 8);
    let delivered_all = |out: &Outcome| {
        out.counts.delivered_unique == 8 && out.counts.acknowledged == 8 && out.counts.attempts == 8
    };
    // 1. Negative control: link budget without coupling equals ideal air.
    let isolated = run(base, Some(&two_cell_rf(None, [11, 11], None)));
    assert_eq!(isolated.counts, ideal.counts);
    assert_eq!(isolated.replay_digest, ideal.replay_digest);
    // 2. Equal-power cross-cell overlap without CSMA: every frame collides.
    let collided = run(base, Some(&two_cell_rf(Some(60), [11, 11], None)));
    assert_eq!(collided.counts.attempts, 8);
    assert_eq!(collided.counts.delivered_unique, 0);
    assert_eq!(collided.counts.acknowledged, 0);
    assert!(collided.rf.as_ref().unwrap().medium_link_drops >= 8);
    // 3. Negative controls: orthogonal channels, or interference below the
    // capture margin, deliver every frame.
    assert!(delivered_all(&run(
        base,
        Some(&two_cell_rf(Some(60), [11, 12], None))
    )));
    assert!(delivered_all(&run(
        base,
        Some(&two_cell_rf(Some(80), [11, 11], None))
    )));
    // 4. CSMA-CA lets cells that hear each other defer instead of colliding.
    let csma = Some(CsmaCa::default());
    let deferred = run(base, Some(&two_cell_rf(Some(60), [11, 11], csma)));
    let rf = deferred.rf.clone().unwrap();
    assert!(rf.cca_busy > 0, "CCA must observe the other cell");
    assert!(deferred.counts.delivered_unique > collided.counts.delivered_unique);
    assert_eq!(
        deferred.counts.attempts + rf.channel_access_failures,
        deferred.counts.generated
    );
    let again = run(base, Some(&two_cell_rf(Some(60), [11, 11], csma)));
    assert_eq!(deferred.counts, again.counts);
    assert_eq!(deferred.replay_digest, again.replay_digest);
    // 5. Hidden terminals: CCA cannot hear a cell it is not coupled to, so
    // CSMA alone does not prevent the collision at a router it cannot hear.
    let mut hidden = two_cell_rf(Some(60), [11, 11], csma);
    hidden.sensor_radio.cca_threshold_dbm = -50;
    let hidden = run(base, Some(&hidden));
    assert_eq!(hidden.rf.as_ref().unwrap().cca_busy, 0);
    assert!(hidden.counts.delivered_unique < deferred.counts.delivered_unique);
    // Pinned deterministic outputs of this fixture (seed 1): regression
    // values, not calibrated predictions.
    assert_eq!(
        (
            deferred.counts.delivered_unique,
            deferred.counts.acknowledged,
            rf.cca_attempts,
            rf.cca_busy
        ),
        (6, 6, 11, 3)
    );
    assert_eq!(
        (hidden.counts.delivered_unique, hidden.counts.acknowledged),
        (1, 0)
    );
    // 6. Invalid or unexplained calibration is rejected.
    let mut bad = two_cell_rf(None, [11, 11], None);
    bad.provenance.clear();
    assert!(bad.validate(2).is_err());
    assert!(two_cell_rf(None, [11, 11], None).validate(3).is_err());
    assert!(two_cell_rf(None, [11, 27], None).validate(2).is_err());
    let mut diagonal = two_cell_rf(None, [11, 11], None);
    diagonal.inter_cell_loss_db[0][0] = Some(1);
    assert!(diagonal.validate(2).is_err());
    6
}
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args == ["--self-test"] {
        self_test();
        return;
    }
    let rf_path = match args.as_slice() {
        [flag, _] if flag == "--scenario" => None,
        [flag, _, rf_flag, path] if flag == "--scenario" && rf_flag == "--rf-config" => {
            Some(path.clone())
        }
        _ => {
            eprintln!(
                "usage: packet-replay --scenario healthy|blackout|retry [--rf-config FILE] OR --self-test"
            );
            std::process::exit(2);
        }
    };
    let key = match args[1].as_str() {
        "healthy" => "healthy",
        "blackout" => "blackout",
        "retry" => "retry",
        _ => {
            eprintln!("unknown scenario");
            std::process::exit(2);
        }
    };
    let c = Config::full(key);
    let rf: Option<RfConfig> = rf_path.map(|path| {
        let text = std::fs::read_to_string(&path).unwrap_or_else(|e| {
            eprintln!("cannot read {path}: {e}");
            std::process::exit(2);
        });
        let rf: RfConfig = serde_json::from_str(&text).unwrap_or_else(|e| {
            eprintln!("invalid rf config {path}: {e}");
            std::process::exit(2);
        });
        if let Err(e) = rf.validate(c.routers) {
            eprintln!("invalid rf config {path}: {e}");
            std::process::exit(2);
        }
        rf
    });
    let out = run(c, rf.as_ref());
    if rf.is_none() {
        full_oracle(c, &out);
    }
    println!("{}", report(c, rf.as_ref(), out));
}
