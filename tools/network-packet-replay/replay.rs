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
    eprintln!("usage: packet-replay --scenario healthy|blackout|retry [--sensors N] [--rf-config FILE] OR --self-test");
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
    if args.len() < 2 || args[0] != "--scenario" || args.len() % 2 != 0 {
        usage();
    }
    for pair in args[2..].chunks_exact(2) {
        match pair[0].as_str() {
            "--rf-config" if rf_path.is_none() => rf_path = Some(&pair[1]),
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
    let c = Config::full(key, sensors.unwrap_or(60_000)).unwrap_or_else(|| {
        eprintln!("sensor count must be a positive multiple of 25 up to 60000");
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
        if let Err(e) = rf.validate(c.routers) {
            eprintln!("invalid rf config {path}: {e}");
            std::process::exit(2);
        }
        rf
    });
    let out = engine::run(c, rf.as_ref());
    if rf.is_none() {
        outcome::full_oracle(c, &out);
    }
    println!("{}", outcome::report(c, rf.as_ref(), out));
}
