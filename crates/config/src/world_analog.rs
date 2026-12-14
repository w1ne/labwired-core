// SPDX-License-Identifier: MIT
//! Sampled world connections into real ADC channels.

use anyhow::{ensure, Context, Result};
use serde::Deserialize;
use std::collections::BTreeSet;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorldAnalogConfig {
    pub name: String,
    #[serde(default = "default_step")]
    pub step_ns: u64,
    pub source: WorldAnalogSource,
    pub sinks: Vec<WorldChannel>,
}

fn default_step() -> u64 {
    1000
}

#[derive(Debug, Deserialize)]
#[serde(untagged, deny_unknown_fields)]
pub enum WorldAnalogSource {
    Dac(WorldChannel),
    Gpio {
        node: String,
        peripheral: String,
        pin: u8,
        high_mv: u16,
    },
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorldChannel {
    pub node: String,
    pub peripheral: String,
    pub channel: u8,
}

impl WorldAnalogConfig {
    pub fn from_interconnect(ic: &crate::InterconnectConfig) -> Result<Self> {
        let cfg: Self = serde_yaml::from_value(serde_yaml::to_value(&ic.config)?)
            .context("world_analog: config")?;
        ensure!(!cfg.name.trim().is_empty(), "world_analog: missing name");
        ensure!(
            (1..=u64::MAX / 1000).contains(&cfg.step_ns),
            "world_analog: invalid step_ns"
        );
        let (source, peripheral) = match &cfg.source {
            WorldAnalogSource::Dac(ch) => (&ch.node, &ch.peripheral),
            WorldAnalogSource::Gpio {
                node,
                peripheral,
                high_mv,
                ..
            } => {
                ensure!(*high_mv > 0, "world_analog: high_mv must be positive");
                (node, peripheral)
            }
        };
        let mut nodes = BTreeSet::from([source]);
        ensure!(
            !peripheral.trim().is_empty(),
            "world_analog: empty source peripheral"
        );
        for sink in &cfg.sinks {
            ensure!(
                !sink.peripheral.trim().is_empty(),
                "world_analog: empty sink peripheral"
            );
            nodes.insert(&sink.node);
        }
        ensure!(
            nodes.len() >= 2 && nodes.len() == ic.nodes.len() && nodes == ic.nodes.iter().collect(),
            "world_analog: nodes must name exactly the owners of the source and sinks across at least two nodes"
        );
        Ok(cfg)
    }
}
