// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

//! Bounded, node-qualified GPIO observations for environment artifacts.

use labwired_core::machine::world_hooks::ObserverRef;
use labwired_core::network::timed_uart::cycles_to_ps;
use labwired_core::world::World;
use serde::Serialize;
use std::collections::BTreeMap;

pub(super) const MAX_WORLD_GPIO_CHANNELS: usize = 64;
const EDGE_CAP_TOTAL: usize = 65_536;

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
    gpio_output_mode: Option<bool>,
    transitions: Vec<Transition>,
    /// Per-pin edges omitted by the shared artifact limit.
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
    transitions_recorded: usize,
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
                gpio_output_mode: None,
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
        Self {
            pins,
            nodes,
            transitions_recorded: 0,
        }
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
                    record_transition(
                        &mut self.pins[index],
                        &mut self.transitions_recorded,
                        edge.cycle,
                        hz.map(|hz| cycles_to_ps(edge.cycle, hz)),
                        edge.value,
                    );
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
                pin.level = machine.gpio_latch(peripheral, number);
                pin.gpio_output_mode = machine.gpio_output_enabled(peripheral, number);
                pin.capture_dropped = capture.capture_dropped;
                pin.observer_dropped = capture.observer_dropped;
            }
        }
        (!self.pins.is_empty())
            .then(|| serde_json::to_value(self.pins).expect("serialize GPIO evidence"))
    }
}

fn record_transition(
    pin: &mut PinEvidence,
    recorded: &mut usize,
    cycle: u64,
    t_ps: Option<u64>,
    value: bool,
) {
    if *recorded < EDGE_CAP_TOTAL {
        *recorded += 1;
        pin.transitions.push(Transition { cycle, t_ps, value });
    } else {
        pin.transitions_dropped += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct LatchMachine;

    impl labwired_core::world::MachineTrait for LatchMachine {
        fn name(&self) -> &str {
            "node"
        }
        fn step(&mut self) -> labwired_core::SimResult<()> {
            Ok(())
        }
        fn reset(&mut self) -> labwired_core::SimResult<()> {
            Ok(())
        }
        fn total_cycles(&self) -> u64 {
            0
        }
        fn read_u8(&self, _: u64) -> labwired_core::SimResult<u8> {
            Ok(0)
        }
        fn write_u8(&mut self, _: u64, _: u8) -> labwired_core::SimResult<()> {
            Ok(())
        }
        fn attach_uart_stream(
            &mut self,
            _: &str,
            _: Box<dyn labwired_core::peripherals::uart::UartStreamDevice>,
        ) -> anyhow::Result<()> {
            Ok(())
        }
        fn gpio_level(&self, _: &str, _: u8, _: bool) -> Option<bool> {
            Some(false)
        }
        fn gpio_latch(&self, _: &str, pin: u8) -> Option<bool> {
            (pin == 1).then_some(true)
        }
        fn gpio_output_enabled(&self, _: &str, _: u8) -> Option<bool> {
            Some(false)
        }
    }

    #[test]
    fn evidence_uses_explicit_latch_and_preserves_unknown() {
        let mut world = World::new("test".into());
        world.machines.insert("node".into(), Box::new(LatchMachine));
        let specs = vec!["node:gpio:1".into(), "node:gpio:2".into()];
        let capture = WorldGpioCapture::arm(&mut world, &specs);
        let result = capture.finish(&mut world).unwrap();
        assert_eq!(result[0]["level"], true);
        assert_eq!(result[0]["gpio_output_mode"], false);
        assert!(result[1]["level"].is_null());
    }

    fn pin() -> PinEvidence {
        PinEvidence {
            reference: String::new(),
            initial: None,
            error: None,
            level: None,
            gpio_output_mode: None,
            transitions: Vec::new(),
            transitions_dropped: 0,
            capture_dropped: 0,
            observer_dropped: 0,
        }
    }

    #[test]
    fn transition_budget_is_shared_and_counts_each_pins_loss() {
        let mut a = pin();
        let mut b = pin();
        let mut recorded = 0;
        for cycle in 0..EDGE_CAP_TOTAL as u64 {
            record_transition(&mut a, &mut recorded, cycle, None, true);
        }
        record_transition(&mut b, &mut recorded, 1, None, false);
        record_transition(&mut a, &mut recorded, 2, None, false);
        assert_eq!(a.transitions.len(), EDGE_CAP_TOTAL);
        assert!(b.transitions.is_empty());
        assert_eq!((a.transitions_dropped, b.transitions_dropped), (1, 1));
    }
}
