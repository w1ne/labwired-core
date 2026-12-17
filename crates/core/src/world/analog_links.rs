// SPDX-License-Identifier: MIT
//! Ideal, sampled wires. Only advance a link after all nodes reach its
//! boundary. No cross-machine callback can look into a faster CPU's future.

use super::{MachineTrait, World};
use crate::{AnalogProbe, SimResult, SimulationError};
use anyhow::{ensure, Context};
use labwired_config::{WorldAnalogConfig, WorldAnalogSource, WorldChannel};
use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone, serde::Serialize, PartialEq, Eq)]
pub struct AnalogSample {
    pub name: String,
    pub t_ps: u64,
    pub mv: Option<u16>,
    pub samples: u64,
}

enum Source {
    Dac(AnalogProbe),
    Pad {
        node: String,
        peripheral: String,
        pin: u8,
        high_mv: u16,
    },
}

pub(super) struct AnalogLink {
    source: Source,
    sinks: Vec<WorldChannel>,
    step_ps: u64,
    pub next_ps: u64,
    pub last: AnalogSample,
}

type Machines = HashMap<String, Box<dyn MachineTrait>>;

impl World {
    pub(super) fn bind_analog_links(
        &mut self,
        configs: Vec<WorldAnalogConfig>,
    ) -> anyhow::Result<()> {
        if configs.is_empty() {
            return Ok(());
        }
        ensure!(
            self.ble.is_none(),
            "world_analog cannot share BLE scheduling"
        );
        let mut claimed = HashSet::new();
        let mut names = HashSet::new();
        for config in configs {
            ensure!(
                names.insert(config.name.clone()),
                "duplicate world_analog name '{}'",
                config.name
            );
            let source = match config.source {
                WorldAnalogSource::Dac(ch) => {
                    let probe = self.machines[&ch.node]
                        .analog_probe(&ch.peripheral, ch.channel)
                        .with_context(|| format!("no analog output {ch:?}"))?;
                    Source::Dac(probe)
                }
                WorldAnalogSource::Gpio {
                    node,
                    peripheral,
                    pin,
                    high_mv,
                } => {
                    ensure!(
                        self.machines[&node].pad_output(&peripheral, pin).is_some(),
                        "world_analog: unknown pad {node}.{peripheral}.{pin}"
                    );
                    Source::Pad {
                        node,
                        peripheral,
                        pin,
                        high_mv,
                    }
                }
            };
            for sink in &config.sinks {
                ensure!(
                    self.machines[&sink.node].can_drive_adc(&sink.peripheral, sink.channel),
                    "world_analog: unavailable ADC input {sink:?}"
                );
                ensure!(
                    claimed.insert((sink.node.clone(), sink.peripheral.clone(), sink.channel))
                        && !self.cosim.as_ref().is_some_and(|c| c.claims_adc(sink)),
                    "world_analog: multiple writers for {sink:?}"
                );
            }
            let mut link = AnalogLink {
                source,
                sinks: config.sinks,
                step_ps: config.step_ns * 1000,
                next_ps: 0,
                last: AnalogSample {
                    name: config.name,
                    t_ps: 0,
                    mv: None,
                    samples: 0,
                },
            };
            link.sample(&mut self.machines, 0)?;
            self.analog_links.push(link);
        }
        Ok(())
    }
}

impl AnalogLink {
    pub(super) fn sample(&mut self, machines: &mut Machines, now: u64) -> SimResult<()> {
        if now < self.next_ps {
            return Ok(());
        }
        let mv = match &self.source {
            Source::Dac(probe) => probe(),
            Source::Pad {
                node,
                peripheral,
                pin,
                high_mv,
            } => machines[node]
                .pad_output(peripheral, *pin)
                .and_then(|out| out.level())
                .map(|high| if high { *high_mv } else { 0 }),
        };
        // A DAC normally starts disabled. Only withdraw a voltage this
        // link has actually applied. GPIO links keep their sample-and-hold
        // semantics when the pad is released.
        let dac_was_driving = matches!(self.source, Source::Dac(_)) && self.last.mv.is_some();
        self.last.t_ps = now;
        self.last.mv = mv;
        self.last.samples += 1;
        if mv.is_some() || dac_was_driving {
            for sink in &self.sinks {
                let machine = machines.get_mut(&sink.node).expect("bound");
                let accepted = match mv {
                    Some(value) => machine.drive_adc(&sink.peripheral, sink.channel, value),
                    None => machine.release_adc(&sink.peripheral, sink.channel),
                };
                if !accepted {
                    let action = if mv.is_some() { "drive" } else { "release" };
                    return Err(SimulationError::Other(format!(
                        "world_analog '{}': cannot {action} ADC input {sink:?}",
                        self.last.name
                    )));
                }
            }
        }
        self.next_ps = now
            .checked_add(self.step_ps)
            .ok_or_else(|| SimulationError::Other("world_analog time overflow".into()))?;
        Ok(())
    }
}
