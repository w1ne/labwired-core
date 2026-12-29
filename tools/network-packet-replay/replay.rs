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

mod engine;
mod medium;
mod outcome;
mod scenario;
mod selftest;
mod wire;

use scenario::{Config, RfConfig};

fn usage() -> ! {
    eprintln!("usage: packet-replay --scenario healthy|blackout|retry [--sensors N] [--period-s SECONDS] [--rf-config FILE] OR --self-test");
    std::process::exit(2);
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args == ["--self-test"] {
        selftest::self_test();
        return;
    }
    let mut rf_path = None;
    let mut sensors = None;
    let mut period = None;
    if args.len() < 2 || args[0] != "--scenario" || args.len() % 2 != 0 {
        usage();
    }
    for pair in args[2..].chunks_exact(2) {
        match pair[0].as_str() {
            "--rf-config" if rf_path.is_none() => rf_path = Some(&pair[1]),
            "--period-s" if period.is_none() => {
                period = Some(pair[1].parse().unwrap_or_else(|_| usage()));
            }
            "--sensors" if sensors.is_none() => {
                sensors = Some(pair[1].parse().unwrap_or_else(|_| usage()));
            }
            _ => usage(),
        }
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
    let c = Config::full(key, sensors.unwrap_or(60_000), period.unwrap_or(300)).unwrap_or_else(|| {
        eprintln!("use a positive multiple of 25 up to 60000 sensors and an interval of at least 5 seconds dividing 3600");
        std::process::exit(2);
    });
    let rf: Option<RfConfig> = rf_path.map(|path| {
        let text = std::fs::read_to_string(path).unwrap_or_else(|e| {
            eprintln!("cannot read {path}: {e}");
            std::process::exit(2);
        });
        let rf: RfConfig = serde_json::from_str(&text).unwrap_or_else(|e| {
            eprintln!("invalid rf config {path}: {e}");
            std::process::exit(2);
        });
        if let Some(w) = rf.link_window {
            if w.sensor >= c.sensors || w.start_ns >= w.end_ns || w.end_ns > c.duration_ns || w.loss_db < 0 {
                eprintln!("link_window needs a sensor, a nonempty interval inside the run and non-negative loss");
                std::process::exit(2);
            }
        }
        if let Some(window) = rf.router_outage {
            if window.cell >= c.routers
                || window.start_ns >= window.end_ns
                || window.end_ns > c.duration_ns
            {
                eprintln!(
                    "router_outage needs a valid cell and a nonempty interval inside the run"
                );
                std::process::exit(2);
            }
        }
        if let Some(size) = rf.burst_size {
            if size == 0 || size > c.sensors / c.routers {
                eprintln!("burst_size must be between 1 and the number of sensors per cell");
                std::process::exit(2);
            }
        }
        if let Err(e) = rf.validate(c.routers) {
            eprintln!("invalid rf config {path}: {e}");
            std::process::exit(2);
        }
        rf
    });
    if !engine::slots_fit(c, rf.as_ref()) {
        eprintln!("reporting interval too short for paired slots with configured radio backoff and clock drift");
        std::process::exit(2);
    }
    let out = engine::run(c, rf.as_ref());
    if rf.is_none() {
        outcome::full_oracle(c, &out);
    }
    println!("{}", outcome::report(c, rf.as_ref(), out));
}
