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

use air::{airtime_ns, fcs, filter, AirFrame, Ieee802154AirBus, RxFilter, TURNAROUND_NS};
use event_scheduler::{EventScheduler, ScheduledEvent, SUBSYSTEM_PERIPHERAL_IDX};
use serde::Serialize;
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

fn radio_filter(address: u64, listening: bool, autoack: bool) -> RxFilter {
    RxFilter {
        listening,
        channel: CHANNEL,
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
fn matching_ack(f: &AirFrame, router: usize, sequence: u8, data_end_ns: u64) -> bool {
    f.source == router
        && f.channel == CHANNEL
        && f.start_ns == data_end_ns + TURNAROUND_NS
        && f.end_ns == data_end_ns + TURNAROUND_NS + airtime_ns(5)
        && f.mpdu.len() == 5
        && f.mpdu[0] & !0x10 == 2
        && f.mpdu[1] == 0
        && f.mpdu[2] == sequence
        && crc_ok(&f.mpdu)
}
fn schedule(s: &mut EventScheduler, at: u64, sensor: usize, round: u32, kind: u32) {
    assert!(sensor < 65_536 && round < 16_384);
    s.schedule(
        at,
        SUBSYSTEM_PERIPHERAL_IDX,
        (round << 18) | ((sensor as u32) << 2) | kind,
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

fn run(c: Config) -> Outcome {
    let started = Instant::now();
    assert!(c.sensors > 0 && c.routers > 0 && c.sensors % c.routers == 0);
    assert!(c.duration_ns % c.period_ns == 0 && c.max_retries <= 1);
    let population = c.sensors / c.routers;
    let rounds = (c.duration_ns / c.period_ns) as usize;
    let gap = c.period_ns / population as u64;
    let exchange_ns = airtime_ns(DATA_LEN) + TURNAROUND_NS + airtime_ns(5) + ACK_GUARD_NS;
    assert!(
        gap >= 2 * exchange_ns,
        "paired slots require nonoverlapping exchanges"
    );
    let mut cells: Vec<Cell> = (0..c.routers)
        .map(|id| {
            let air = Ieee802154AirBus::with_listening_snapshot();
            let router = air.register().unwrap();
            let router_filter = radio_filter(0xFFFF_0000 + id as u64, true, true);
            air.set_filter(router, &router_filter);
            if id < c.affected_cells {
                air.add_interference_window(CHANNEL, c.fault_start_ns, c.fault_end_ns)
                    .unwrap();
            }
            Cell {
                air,
                router,
                router_filter,
                next_free_ns: 0,
            }
        })
        .collect();
    let mut endpoints = Vec::with_capacity(c.sensors);
    let mut filters = Vec::with_capacity(c.sensors);
    for id in 0..c.sensors {
        let cell = &cells[id % c.routers];
        let endpoint = cell.air.register().unwrap();
        let f = radio_filter(id as u64 + 1, false, false);
        cell.air.set_filter(endpoint, &f);
        endpoints.push(endpoint);
        filters.push(f);
    }
    let mut s = EventScheduler::new();
    for id in 0..c.sensors {
        schedule(&mut s, (id / c.routers) as u64 * gap, id, 0, TX);
    }
    let mut in_flight: Vec<Option<InFlight>> = (0..c.sensors).map(|_| None).collect();
    let samples = c.sensors * rounds;
    let mut delivered = vec![0u64; samples.div_ceil(64)];
    let mut acknowledged = vec![0u64; samples.div_ceil(64)];
    let mut out = Outcome {
        counts: Counts::default(),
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
            let kind = ev.event_token & 3;
            let id = ((ev.event_token >> 2) & 0xFFFF) as usize;
            let round = ev.event_token >> 18;
            let cell_id = id % c.routers;
            let bin = (now * BINS as u64 / c.duration_ns) as usize;
            let cell = &mut cells[cell_id];
            let created_ns = round as u64 * c.period_ns + (id / c.routers) as u64 * gap;
            if kind == TX || kind == RETRY {
                let retry = kind == RETRY;
                assert!(in_flight[id].is_none());
                assert!(
                    now >= cell.next_free_ns,
                    "scenario allowed overlapping RF transactions"
                );
                cell.next_free_ns = now + exchange_ns;
                if !retry {
                    out.counts.generated += 1;
                    out.cells[cell_id].counts.generated += 1;
                    out.timeline[bin].counts.generated += 1;
                    if (round as usize + 1) < rounds {
                        schedule(&mut s, created_ns + c.period_ns, id, round + 1, TX);
                    }
                }
                filters[id].listening = true;
                cell.air.set_filter(endpoints[id], &filters[id]);
                let frame = mpdu(id, cell_id, round, created_ns);
                let before = cell.air.interference_drops();
                let data_end = cell
                    .air
                    .transmit(endpoints[id], CHANNEL, frame.clone(), now);
                assert_eq!(data_end, now + airtime_ns(DATA_LEN));
                let drops = cell.air.interference_drops() - before;
                out.counts.attempts += 1;
                out.counts.interference_drops += drops;
                out.cells[cell_id].counts.attempts += 1;
                out.cells[cell_id].counts.interference_drops += drops;
                out.timeline[bin].counts.attempts += 1;
                out.timeline[bin].counts.interference_drops += drops;
                in_flight[id] = Some(InFlight {
                    mpdu: frame,
                    started_ns: now,
                    created_ns,
                    round,
                    retry,
                });
                schedule(
                    &mut s,
                    now + exchange_ns,
                    id,
                    round,
                    if retry { RETRY_COMPLETE } else { COMPLETE },
                );
                digest(
                    &mut out.replay_digest,
                    &[now, id as u64, round as u64, kind as u64, drops],
                );
            } else {
                let tx = in_flight[id].take().unwrap();
                assert_eq!(tx.round, round);
                assert_eq!(tx.retry, kind == RETRY_COMPLETE);
                let sample_index = round as usize * c.sensors + id;
                let received = cell.air.take_received(cell.router, 0, now);
                assert!(
                    received.len() <= 1,
                    "unexpected cross-transaction observation"
                );
                for frame in received {
                    assert_eq!(frame.mpdu, tx.mpdu, "router observed a different sample");
                    assert_eq!(frame.source, endpoints[id]);
                    assert_eq!(frame.channel, CHANNEL);
                    assert!(
                        filter(&cell.router_filter, &frame.mpdu).accepted && crc_ok(&frame.mpdu)
                    );
                    let sample_id = u64::from_le_bytes(frame.mpdu[21..29].try_into().unwrap());
                    assert_eq!(sample_id, ((id as u64) << 32) | round as u64);
                    let is_new = mark_unique(&mut delivered, sample_index);
                    if is_new {
                        let latency = frame.end_ns - tx.created_ns;
                        let delivery_bin = (frame.end_ns * BINS as u64 / c.duration_ns) as usize;
                        out.counts.delivered_unique += 1;
                        out.cells[cell_id].counts.delivered_unique += 1;
                        out.timeline[delivery_bin].counts.delivered_unique += 1;
                        out.total_latency_ns += u128::from(latency);
                        out.max_latency_ns = out.max_latency_ns.max(latency);
                        if tx.retry {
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
                let ack_frames = cell.air.take_received(endpoints[id], tx.started_ns, now);
                let ack = ack_frames.iter().any(|frame| {
                    matching_ack(
                        frame,
                        cell.router,
                        round as u8,
                        tx.started_ns + airtime_ns(DATA_LEN),
                    )
                });
                assert!(ack_frames.len() <= 1);
                if ack {
                    if mark_unique(&mut acknowledged, sample_index) {
                        out.counts.acknowledged += 1;
                        out.cells[cell_id].counts.acknowledged += 1;
                        out.timeline[bin].counts.acknowledged += 1;
                    }
                } else if !tx.retry && c.max_retries > 0 {
                    let retry_at = tx.started_ns + c.retry_delay_ns;
                    assert!(retry_at > now && retry_at + exchange_ns < c.duration_ns);
                    schedule(&mut s, retry_at, id, round, RETRY);
                }
                filters[id].listening = false;
                cell.air.set_filter(endpoints[id], &filters[id]);
                digest(
                    &mut out.replay_digest,
                    &[now, id as u64, round as u64, u64::from(ack)],
                );
            }
        }
    }
    assert!(in_flight.iter().all(Option::is_none));
    assert_eq!(out.counts.generated, samples as u64);
    assert!(out.counts.delivered_unique <= out.counts.generated);
    assert!(out.counts.acknowledged <= out.counts.delivered_unique);
    assert!(out.counts.attempts >= out.counts.generated);
    assert_eq!(
        delivered
            .iter()
            .map(|n| u64::from(n.count_ones()))
            .sum::<u64>(),
        out.counts.delivered_unique
    );
    for cell in &cells {
        out.pending_evictions += cell.air.pending_evictions();
        out.registered_endpoints += cell.air.registered_count();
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
fn report(c: Config, out: Outcome) -> Value {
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
    let healthy = run(base);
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
    let ack_retry = run(lost_ack);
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
    let data_retry = run(lost_data);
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
    let replay = run(lost_data);
    assert_eq!(data_retry.counts, replay.counts);
    assert_eq!(data_retry.timeline, replay.timeline);
    assert_eq!(data_retry.replay_digest, replay.replay_digest);
    println!(
        "{}",
        json!({"self_tests_passed":4,"ack_only_loss_retry_deduplicated":true,
        "data_loss_recovery":true,"deterministic_replay":true})
    );
}
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args == ["--self-test"] {
        self_test();
        return;
    }
    if args.len() != 2 || args[0] != "--scenario" {
        eprintln!("usage: packet-replay --scenario healthy|blackout|retry OR --self-test");
        std::process::exit(2);
    }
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
    let out = run(c);
    full_oracle(c, &out);
    println!("{}", report(c, out));
}
