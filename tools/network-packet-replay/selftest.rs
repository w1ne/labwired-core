// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT
//! Small runs with exact expected counts, and RF mechanism checks with
//! negative controls. Fixture values are illustrative, not measured.
use crate::air::{airtime_ns, fcs, CsmaCa, Ieee802154AirBus, RadioPhy, TURNAROUND_NS};
use crate::engine::run;
use crate::medium::MediumTotals;
use crate::outcome::{report, Counts, Outcome};
use crate::scenario::{Config, RfConfig, DATA_LEN, SECOND};
use crate::wire::radio_filter;
use serde_json::json;

pub fn self_test() {
    assert_eq!(fcs(b"123456789"), 0x2189);
    let small = Config::full("retry", 100, 60).unwrap();
    let result = run(small, None);
    crate::outcome::full_oracle(small, &result);
    assert_eq!(result.counts.recovered, 1200);
    assert!(Config::full("healthy", 101, 300).is_none());
    assert!(Config::full("healthy", 100, 7).is_none());
    assert!(!crate::engine::slots_fit(
        Config::full("healthy", 60_000, 5).unwrap(),
        None
    ));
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
    let summary = crate::outcome::report(lost_ack, None, ack_retry);
    assert_eq!(summary["events_processed"], 4);
    assert_eq!(summary["sensors_by_unique_deliveries"], json!({"1": 1}));
    assert_eq!(summary["p99_latency_ms"], data_end as f64 / 1e6);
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
    sustained_replay_reclaims_ack_history(base);
    fidelity_warnings_reject_the_run();
    let rf = rf_self_test();
    println!(
        "{}",
        json!({"self_tests_passed":6 + rf,"ack_only_loss_retry_deduplicated":true,
        "data_loss_recovery":true,"deterministic_replay":true,"fidelity_fail_closed":true,
        "rf_checks_passed":rf})
    );
}

/// More exchanges than the air's 256-frame depth, on both medium types.
/// One-second slots make every transmission and ACK independently predictable.
fn sustained_replay_reclaims_ack_history(base: Config) {
    let c = Config {
        sensors: 300,
        ..base
    };
    let expected = Counts {
        generated: 300,
        delivered_unique: 300,
        attempts: 300,
        acknowledged: 300,
        ..Counts::default()
    };
    let ideal = run(c, None);
    assert_eq!(ideal.counts, expected);
    assert_eq!(ideal.pending_evictions, 0);

    let mut rf = two_cell_rf(
        None,
        [11, 12],
        Some(CsmaCa {
            min_be: 3,
            max_be: 5,
            max_backoffs: 4,
        }),
    );
    rf.cell_channels.truncate(1);
    rf.inter_cell_loss_db = vec![vec![None]];
    let shared = run(c, Some(&rf));
    assert_eq!(shared.counts, expected);
    assert_eq!(shared.pending_evictions, 0);
    let counts = shared.rf.as_ref().unwrap();
    assert_eq!((counts.cca_attempts, counts.cca_busy), (300, 0));
    assert_eq!(
        (
            counts.medium_late_publications,
            counts.medium_history_evictions
        ),
        (0, 0)
    );

    // Equal-time publications must still collide after earlier requests have
    // been settled. Removing cross-cell coupling is the negative control.
    let pairs = Config {
        sensors: 600,
        routers: 2,
        ..base
    };
    let collided = run(pairs, Some(&two_cell_rf(Some(60), [11, 11], None)));
    assert_eq!(
        (
            collided.counts.attempts,
            collided.counts.delivered_unique,
            collided.counts.acknowledged,
            collided.pending_evictions
        ),
        (600, 0, 0, 0)
    );
    let isolated = run(pairs, Some(&two_cell_rf(None, [11, 11], None)));
    assert_eq!(
        (
            isolated.counts.attempts,
            isolated.counts.delivered_unique,
            isolated.counts.acknowledged,
            isolated.pending_evictions
        ),
        (600, 600, 600, 0)
    );
}
/// Every air fidelity warning rejects the run, and the counters are
/// collected from the production air.
fn fidelity_warnings_reject_the_run() {
    let clean = MediumTotals::default();
    assert_eq!(clean.fidelity_failure(), None, "negative control");
    for bad in [
        MediumTotals {
            pending_evictions: 1,
            ..clean
        },
        MediumTotals {
            late_publications: 1,
            ..clean
        },
        MediumTotals {
            history_evictions: 1,
            ..clean
        },
    ] {
        assert!(bad.fidelity_failure().is_some(), "{bad:?}");
    }
    // A transmission before the declared progress is a late publication.
    let air = Ieee802154AirBus::new();
    let a = air.register().unwrap();
    assert_eq!(MediumTotals::of(&air).fidelity_failure(), None);
    air.set_progress_watermark(SECOND);
    air.transmit(a, 11, vec![0x41, 0x88, 0, 0xCD, 0xAB, 0xFF, 0xFF, 0, 0], 0);
    let late = MediumTotals::of(&air);
    assert_eq!((late.late_publications, late.history_evictions), (1, 0));
    assert!(late.fidelity_failure().is_some());
    // Timed receive settings beyond the per-radio depth, with no declared
    // progress, are history evictions.
    let air = Ieee802154AirBus::new();
    let b = air.register().unwrap();
    for i in 0..300u64 {
        let channel = if i % 2 == 0 { 11 } else { 12 };
        air.set_filter_at(b, &radio_filter(1, channel, true, true), i * SECOND);
    }
    let evicted = MediumTotals::of(&air);
    assert_eq!(evicted.late_publications, 0);
    assert!(evicted.history_evictions > 0);
    assert!(evicted.fidelity_failure().is_some());
}
/// Illustrative two-cell geometry for mechanism checks. It is not a
/// measurement of any IoT deployment or board.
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
        cell_clock_ppm: None,
        burst_size: None,
        router_outage: None,
        link_window: None,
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
    // Silence one router for round one. Its co-channel peer stays up.
    let mut muted = two_cell_rf(None, [11, 11], None);
    muted.router_outage = Some(crate::scenario::RouterOutage {
        cell: 0,
        start_ns: 0,
        end_ns: base.period_ns,
    });
    let restored = run(base, Some(&muted));
    assert_eq!(restored.counts.attempts, 8);
    assert_eq!(restored.cells[0].counts.delivered_unique, 2);
    assert_eq!(restored.cells[1].counts.delivered_unique, 4);
    assert_eq!(restored.counts.acknowledged, 6);
    // In each isolated cell the first pair collides. The third sensor
    // keeps its slot and gets an ACK in both rounds.
    let mut burst = two_cell_rf(None, [11, 11], None);
    burst.burst_size = Some(2);
    let grouped = run(Config { sensors: 6, ..base }, Some(&burst));
    assert_eq!(grouped.counts.generated, 12);
    assert_eq!(grouped.counts.delivered_unique, 4);
    assert_eq!(grouped.counts.acknowledged, 4);
    // 2. Equal-power cross-cell overlap without CSMA: every frame collides.
    let collided = run(base, Some(&two_cell_rf(Some(60), [11, 11], None)));
    assert_eq!(collided.counts.attempts, 8);
    assert_eq!(collided.counts.delivered_unique, 0);
    assert_eq!(collided.counts.acknowledged, 0);
    assert!(collided.rf.as_ref().unwrap().medium_link_drops >= 8);
    // Opposite 20 ppm clocks still collide at t=0 but separate by 6 ms
    // at the second slot, long enough for both data and ACK.
    let mut drift = two_cell_rf(Some(60), [11, 11], None);
    drift.cell_clock_ppm = Some(vec![-20, 20]);
    let shifted = run(base, Some(&drift));
    assert_eq!(shifted.counts.delivered_unique, 6);
    assert_eq!(shifted.counts.acknowledged, 6);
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
    // 6. The blackout acts per channel of the shared medium. Declaring only
    // cell 0 silences cell 1 too when both share channel 11, and the report
    // names both; on separate channels only cell 0 loses its frame.
    let outage = Config {
        affected_cells: 1,
        fault_end_ns: SECOND,
        ..base
    };
    let shared = run(outage, Some(&two_cell_rf(None, [11, 11], None)));
    let drops = |out: &Outcome| -> Vec<u64> {
        out.cells
            .iter()
            .map(|c| c.counts.interference_drops)
            .collect()
    };
    assert_eq!(drops(&shared), [1, 1]);
    assert_eq!(shared.counts.delivered_unique, 6);
    let fault = report(outage, Some(&two_cell_rf(None, [11, 11], None)), shared)["scenario"]
        ["fault"]
        .clone();
    assert_eq!(
        fault,
        json!({"start_s": 0, "end_s": 1, "declared_cells": 1, "affected_cells": 2,
            "affected_cell_ids": [0, 1], "channels": [11]})
    );
    // Negative control: orthogonal channels confine the blackout to cell 0.
    let split = run(outage, Some(&two_cell_rf(None, [11, 12], None)));
    assert_eq!(drops(&split), [1, 0]);
    assert_eq!(split.counts.delivered_unique, 7);
    assert_eq!(
        (
            split.blackout.cells.as_slice(),
            split.blackout.channels.as_slice()
        ),
        (&[0][..], &[11][..])
    );
    // Cell 1 completes first and resolves cell 0's earlier ACK decision.
    // Only that ACK overlaps the blackout; its owner is the cell 0 router.
    let staggered = Config {
        key: "staggered-ack-blackout",
        sensors: 2,
        duration_ns: 300 * SECOND,
        fault_start_ns: 2_500_000,
        fault_end_ns: 2_900_000,
        affected_cells: 1,
        ..base
    };
    let mut staggered_rf = two_cell_rf(None, [11, 12], Some(CsmaCa::default()));
    staggered_rf.seed = 4;
    let ack_loss = run(staggered, Some(&staggered_rf));
    assert_eq!(drops(&ack_loss), [1, 0]);
    assert_eq!(ack_loss.counts.interference_drops, 1);
    assert_eq!(ack_loss.counts.delivered_unique, 2);
    assert_eq!(ack_loss.counts.acknowledged, 1);
    assert_eq!(ack_loss.timeline[0].counts.interference_drops, 1);
    let no_blackout = run(
        Config {
            affected_cells: 0,
            ..staggered
        },
        Some(&staggered_rf),
    );
    assert_eq!(drops(&no_blackout), [0, 0]);
    assert_eq!(no_blackout.counts.delivered_unique, 2);
    assert_eq!(no_blackout.counts.acknowledged, 2);
    // 7. Invalid or unexplained calibration is rejected.
    let mut bad = two_cell_rf(None, [11, 11], None);
    bad.provenance.clear();
    assert!(bad.validate(2).is_err());
    assert!(two_cell_rf(None, [11, 11], None).validate(3).is_err());
    assert!(two_cell_rf(None, [11, 27], None).validate(2).is_err());
    let mut diagonal = two_cell_rf(None, [11, 11], None);
    diagonal.inter_cell_loss_db[0][0] = Some(1);
    assert!(diagonal.validate(2).is_err());
    7
}
