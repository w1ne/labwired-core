// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
//
// This software is released under the MIT License.
// See the LICENSE file in the project root for full license information.

//! One integration-test binary for the `world` group. Every other file in this
//! directory is a module: a test that was `<name>` in its own `<file>` binary
//! is now `<file>::<name>` here. Run one former file with
//! `cargo test -p labwired-core --test world <file>::`.
//!
//! Tests that mutate process-global state (environment variables, the working
//! directory, the global allocator), tests behind a cargo feature and tests the
//! CI shard classification names individually keep their own top-level
//! binaries; the reasons are listed next to the `[[test]]` entries in
//! `crates/core/Cargo.toml`.

mod multi_node_iot;
mod world_can_bus;
mod world_can_perf;
mod world_can_timed;
mod world_can_twai;
mod world_determinism;
mod world_ethernet;
mod world_gpio_net_buses;
mod world_manifest_validation;
mod world_node_factory;
mod world_uart_network;
mod world_yaml_and_plugin;
