// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

//! Bounded, node-qualified GPIO observations for environment artifacts.

use labwired_core::machine::world_hooks::ObserverRef;
use labwired_core::network::timed_uart::cycles_to_ps;
use labwired_core::world::World;
use serde::Serialize;
use std::collections::BTreeMap;

const EDGE_CAP_PER_PIN: usize = 65_536;

#[derive(Serialize)]
struct Transition {
    cycle: u64,
    t_ps: Option<u64>,
    value: bool,
}

#[derive(Serialize)]
struct PinEvidence {
    #[serde(rename = "ref")]
    reference: String,
    initial: Option<bool>,
    error: Option<String>,
    level: Option<bool>,
    output_enabled: Option<bool>,
    transitions: Vec<Transition>,
    /// Per-pin edges omitted by the artifact limit.
    transitions_dropped: u64,
    /// Shared capture-ring loss for this node, potentially affecting any pin.
    capture_dropped: u64,
    /// Shared observer-buffer loss for this node, potentially affecting any pin.
    observer_dropped: u64,
}

struct NodeCapture {
    indices: Vec<usize>,
    cursor: u64,
    capture_dropped: u64,
    observer_dropped: u64,
}

pub(super) struct WorldGpioCapture {
    pins: Vec<PinEvidence>,
    nodes: BTreeMap<String, NodeCapture>,
}

impl WorldGpioCapture {
    // Specs were validated by the environment runner before arming.
    pub(super) fn arm(world: &mut World, specs: &[String]) -> Self {
        let mut grouped: BTreeMap<String, Vec<(usize, ObserverRef)>> = BTreeMap::new();
        let mut pins = Vec::new();
        for (index, spec) in specs.iter().enumerate() {
            let mut fields = spec.split(':');
            let node = fields.next().unwrap();
            let peripheral = fields.next().unwrap();
            let pin = fields.next().unwrap().parse().unwrap();
            grouped.entry(node.to_string()).or_default().push((
                index,
                ObserverRef {
                    kind: "gpio".into(),
                    peripheral: peripheral.into(),
                    pin,
                    line: None,
                },
            ));
            pins.push(PinEvidence {
                reference: spec.clone(),
                initial: None,
                error: None,
                level: None,
                output_enabled: None,
                transitions: Vec::new(),
                transitions_dropped: 0,
                capture_dropped: 0,
                observer_dropped: 0,
            });
        }
        let mut nodes = BTreeMap::new();
        for (node, refs) in grouped {
            let machine = world.machines.get_mut(&node).unwrap();
            let watch: Vec<_> = refs.iter().map(|(_, r)| r.clone()).collect();
            for ((index, _), row) in refs.iter().zip(machine.observer_watch(&watch)) {
                pins[*index].initial = row.initial;
                pins[*index].error = row.error;
            }
            nodes.insert(
                node,
                NodeCapture {
                    indices: refs.iter().map(|(i, _)| *i).collect(),
                    cursor: 0,
                    capture_dropped: 0,
                    observer_dropped: 0,
                },
            );
        }
        Self { pins, nodes }
    }

    pub(super) fn drain(&mut self, world: &mut World) {
        for (node, capture) in &mut self.nodes {
            let hz = world.node_hz(node);
            let batch = world
                .machines
                .get_mut(node)
                .unwrap()
                .observer_edges(capture.cursor);
            capture.observer_dropped += batch
                .cursor
                .saturating_sub(capture.cursor)
                .saturating_sub(batch.edges.len() as u64);
            capture.cursor = batch.cursor;
            capture.capture_dropped = batch.dropped;
            for edge in batch.edges {
                if let Some(&index) = capture.indices.get(edge.ch as usize) {
                    let pin = &mut self.pins[index];
                    if pin.transitions.len() < EDGE_CAP_PER_PIN {
                        pin.transitions.push(Transition {
                            cycle: edge.cycle,
                            t_ps: hz.map(|hz| cycles_to_ps(edge.cycle, hz)),
                            value: edge.value,
                        });
                    } else {
                        pin.transitions_dropped += 1;
                    }
                }
            }
        }
    }

    pub(super) fn finish(mut self, world: &mut World) -> Option<serde_json::Value> {
        self.drain(world);
        for (node, capture) in &self.nodes {
            let machine = &world.machines[node];
            for &index in &capture.indices {
                let pin = &mut self.pins[index];
                let mut fields = pin.reference.split(':');
                fields.next();
                let peripheral = fields.next().unwrap();
                let number = fields.next().unwrap().parse().unwrap();
                pin.level = machine.gpio_level(peripheral, number, true);
                pin.output_enabled = machine.gpio_output_enabled(peripheral, number);
                pin.capture_dropped = capture.capture_dropped;
                pin.observer_dropped = capture.observer_dropped;
            }
        }
        (!self.pins.is_empty())
            .then(|| serde_json::to_value(self.pins).expect("serialize GPIO evidence"))
    }
}
