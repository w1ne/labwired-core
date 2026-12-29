// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT
//! Replay counters, the closed-form oracle and the JSON report.
use crate::air::airtime_ns;
use crate::medium::Blackout;
use crate::scenario::{Config, RfConfig, BINS, DATA_LEN, SECOND};
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;

#[derive(Default, Clone, Serialize, PartialEq, Eq, Debug)]
pub struct Counts {
    pub generated: u64,
    pub delivered_unique: u64,
    pub attempts: u64,
    pub interference_drops: u64,
    pub recovered: u64,
    pub acknowledged: u64,
    pub duplicate_deliveries: u64,
}
#[derive(Default, Clone, Serialize, PartialEq, Eq, Debug)]
pub struct RfCounts {
    pub cca_attempts: u64,
    pub cca_busy: u64,
    pub channel_access_failures: u64,
    /// Lost samples whose deferred retry would end after the horizon.
    pub retries_beyond_horizon: u64,
    /// Medium-wide (frame, listening receiver) pairs not decoded, including
    /// other cells' frames that a router or awake sensor could not decode.
    pub medium_link_drops: u64,
    /// Air fidelity warnings; a run with either nonzero is rejected, so a
    /// report always shows 0.
    pub medium_late_publications: u64,
    pub medium_history_evictions: u64,
}
#[derive(Default, Clone, Serialize, PartialEq, Eq, Debug)]
pub struct TimelineBin {
    pub start_s: u64,
    pub end_s: u64,
    #[serde(flatten)]
    pub counts: Counts,
}
#[derive(Default, Clone, Serialize, PartialEq, Eq, Debug)]
pub struct CellReport {
    pub id: usize,
    pub sensors: usize,
    #[serde(flatten)]
    pub counts: Counts,
}
pub struct Outcome {
    pub counts: Counts,
    pub rf: Option<RfCounts>,
    pub blackout: Blackout,
    pub timeline: Vec<TimelineBin>,
    pub cells: Vec<CellReport>,
    pub events_processed: u64,
    deliveries: Vec<u64>,
    latency_ns: BTreeMap<u64, u64>,
    pub total_latency_ns: u128,
    pub max_latency_ns: u64,
    pub recovered_latency_ns: u128,
    pub recovered_max_latency_ns: u64,
    pub pending_evictions: u64,
    pub registered_endpoints: usize,
    pub scheduler_high_water: u32,
    pub scheduler_past_clamps: u64,
    pub replay_digest: u64,
    pub wall_s: f64,
    pub peak_rss_kib: u64,
}
impl Outcome {
    pub fn new(c: &Config, rf: bool, blackout: Blackout) -> Self {
        Self {
            counts: Counts::default(),
            rf: rf.then(RfCounts::default),
            blackout,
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
                    sensors: c.sensors / c.routers,
                    ..CellReport::default()
                })
                .collect(),
            events_processed: 0,
            deliveries: vec![0; c.sensors],
            latency_ns: BTreeMap::new(),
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
        }
    }
    pub fn record_delivery(&mut self, sender: usize, latency: u64) {
        self.deliveries[sender] += 1;
        *self.latency_ns.entry(latency).or_default() += 1;
        self.total_latency_ns += u128::from(latency);
        self.max_latency_ns = self.max_latency_ns.max(latency);
    }

    // Nearest rank over unique deliveries, including successful retries.
    fn percentile_ms(&self, percent: u64) -> Option<f64> {
        let rank = (self.counts.delivered_unique * percent).div_ceil(100);
        let mut cumulative = 0;
        for (&ns, &count) in &self.latency_ns {
            cumulative += count;
            if cumulative >= rank {
                return Some(ns as f64 / 1e6);
            }
        }
        None
    }

    /// Add `delta` to the run, one cell and one timeline bin.
    pub fn count(&mut self, cell: usize, bin: usize, delta: impl Fn(&mut Counts)) {
        delta(&mut self.counts);
        delta(&mut self.cells[cell].counts);
        delta(&mut self.timeline[bin].counts);
    }
}

pub fn full_oracle(c: Config, out: &Outcome) {
    // Independent arithmetic oracle. In this fixed scenario every cell has
    // equal population and slots; the outage covers whole reporting rounds.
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
pub fn report(c: Config, rf: Option<&RfConfig>, out: Outcome) -> Value {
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
    let mut sensors_by_deliveries = BTreeMap::new();
    for &count in &out.deliveries {
        *sensors_by_deliveries.entry(count).or_insert(0_u64) += 1;
    }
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
        "events_processed": out.events_processed,
        "sensors_by_unique_deliveries": sensors_by_deliveries,
        "p50_latency_ms": out.percentile_ms(50),
        "p95_latency_ms": out.percentile_ms(95),
        "p99_latency_ms": out.percentile_ms(99),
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
        // The blackout acts per channel of the shared medium: report the
        // cells and channels it actually covered, not only the declared cells.
        scenario.insert("fault".into(), json!({
            "start_s": c.fault_start_ns / SECOND, "end_s": c.fault_end_ns / SECOND,
            "declared_cells": c.affected_cells,
            "affected_cells": out.blackout.cells.len(),
            "affected_cell_ids": out.blackout.cells,
            "channels": out.blackout.channels,
        }));
        scenario.insert("medium".into(), json!("production Ieee802154AirBus with listening snapshot and opt-in link budget; one shared medium for all cells; cross-cell coupling only through declared group path loss; declared blackout on every channel of a declared cell"));
        scenario.insert("schedule".into(), json!(if rf.csma.is_some() {
            "paired fixed slots; unslotted CSMA-CA (backoff, 8-symbol CCA, 12-symbol turnaround) before every data frame; no MAC frame retries"
        } else {
            "paired fixed slots; data sent at the slot without CCA; no MAC frame retries"
        }));
        if let Some(window) = rf.link_window {
            scenario.insert("link_window".into(), json!(window));
        }
        if let Some(window) = rf.router_outage {
            scenario.insert("router_outage".into(), json!(window));
        }
        if let Some(size) = rf.burst_size {
            scenario.insert("burst_size".into(), json!(size));
        }
        if let Some(ppm) = &rf.cell_clock_ppm {
            scenario.insert("cell_clock_ppm".into(), json!(ppm));
        }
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
