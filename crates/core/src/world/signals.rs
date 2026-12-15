// SPDX-License-Identifier: MIT
//! Passive wire observations. Only the existing GPIO nets, firmware and
//! peripheral models drive lines. Each wire is merged on its own horizon,
//! so combine traces by delivery time, never in scheduler invocation order.

use super::{AnalogSample, World};
use crate::network::gpio_net::GpioNet;
use crate::peripherals::spi_gpio::SpiGpioMode;
use labwired_config::{GpioNetConfig, WireRole};
use serde::Serialize;
use std::collections::{BTreeMap, HashSet, VecDeque};

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct GpioTransition {
    pub port: String,
    pub pin: u8,
    pub time_ns: u64,
    pub high: bool,
}

/// Passive observations of one machine, including pads outside world nets.
#[derive(Debug, PartialEq, Serialize)]
pub struct WorldNodeReport {
    pub gpio_transitions: Vec<GpioTransition>,
    pub gpio_truncated: bool,
    pub motors: Vec<crate::bus::MotorSnapshot>,
}

impl Default for WorldNodeReport {
    fn default() -> Self {
        Self {
            gpio_transitions: Vec::new(),
            gpio_truncated: true,
            motors: Vec::new(),
        }
    }
}

#[derive(Debug, Default, PartialEq, Serialize)]
pub struct WorldSignalReport {
    pub nodes: BTreeMap<String, WorldNodeReport>,
    pub spi: Vec<SpiByte>,
    pub i2c: Vec<I2cByte>,
    pub pwm: Vec<PwmCycle>,
    pub analog: Vec<AnalogSample>,
    pub truncated: bool,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct SpiByte {
    pub bus: String,
    pub cs: String,
    pub t_ps: u64,
    pub mosi: Option<u8>,
    pub miso: Option<u8>,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct I2cByte {
    pub bus: String,
    pub t_ps: u64,
    pub address: u8,
    pub read: bool,
    pub is_address: bool,
    pub byte: u8,
    pub ack: bool,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct PwmCycle {
    pub bus: String,
    pub t_ps: u64,
    pub period_ps: u64,
    pub high_ps: u64,
}

// At overflow the front becomes the new initial state. Never start a byte
// in the middle of a selection or I2C transfer after losing its prefix.
const MAX_STATES: usize = 16_384;
type State = (u64, Option<bool>);

pub(super) struct WireTrace {
    pub bus: String,
    pub role: WireRole,
    name: String,
    mode: SpiGpioMode,
    states: VecDeque<State>,
    truncated: bool,
}

pub(super) fn wire_traces(
    configs: &[GpioNetConfig],
    nets: &[GpioNet],
) -> anyhow::Result<Vec<Option<WireTrace>>> {
    let mut seen = HashSet::new();
    let mut traces = Vec::new();
    for (cfg, net) in configs.iter().zip(nets) {
        let (Some(bus), Some(role)) = (&cfg.bus, cfg.role) else {
            traces.push(None);
            continue;
        };
        let select = (role == WireRole::Cs).then_some(&net.name);
        anyhow::ensure!(
            seen.insert((bus, role, select)),
            "duplicate {role:?} wire on bus '{bus}'"
        );
        let mut wire = WireTrace {
            bus: bus.clone(),
            role,
            name: net.name.clone(),
            mode: SpiGpioMode::from_mode(cfg.mode.unwrap_or(0), cfg.lsb_first.unwrap_or(false)),
            states: VecDeque::new(),
            truncated: false,
        };
        wire.observe(0, net);
        traces.push(Some(wire));
    }
    Ok(traces)
}

impl WireTrace {
    pub(super) fn observe(&mut self, t: u64, net: &GpioNet) {
        let level = net.observed_level(matches!(self.role, WireRole::Miso | WireRole::Mosi));
        if self.states.back().is_some_and(|s| s.1 == level) {
            return;
        }
        if self.states.len() == MAX_STATES {
            self.states.pop_front();
            self.truncated = true;
        }
        self.states.push_back((t, level));
    }

    fn edges(&self, now: u64) -> impl Iterator<Item = State> + '_ {
        self.states
            .iter()
            .copied()
            .skip(1)
            .take_while(move |s| s.0 <= now)
    }

    fn before(&self, t: u64) -> Option<bool> {
        let i = self.states.partition_point(|s| s.0 < t);
        self.states[i.checked_sub(1)?].1
    }

    fn spi(&self, cs: &Self, data: [Option<&Self>; 2], now: u64, out: &mut Vec<SpiByte>) {
        let mut selected = None;
        let mut bits = 0;
        let mut bytes = [Some(0); 2];
        for (t, level) in self.edges(now) {
            if !level.is_some_and(|sck| self.mode.samples(sck)) || self.before(t).is_none() {
                continue;
            }
            // CS wins a tie with SCK. Do not join a partial byte across CS pulses.
            let i = cs.states.partition_point(|s| s.0 <= t);
            if i == 0 || (i == 1 && cs.truncated) {
                continue;
            }
            let (start, select) = cs.states[i - 1];
            if select != Some(false) || start == t || start < self.states[0].0 {
                continue;
            }
            if selected != Some(start) || bits == 8 {
                selected = Some(start);
                bits = 0;
                bytes = [Some(0); 2];
            }
            for (byte, wire) in bytes.iter_mut().zip(data) {
                match (byte.as_mut(), wire.and_then(|w| w.before(t))) {
                    (Some(value), Some(bit)) => self.mode.set_bit(value, bits, bit),
                    _ => *byte = None,
                }
            }
            bits += 1;
            if bits == 8 {
                out.push(SpiByte {
                    bus: self.bus.clone(),
                    cs: cs.name.clone(),
                    t_ps: t,
                    mosi: bytes[0],
                    miso: bytes[1],
                });
            }
        }
    }

    fn i2c(&self, sda: &Self, now: u64, out: &mut Vec<I2cByte>) {
        // Only a START (including repeated START) establishes alignment.
        // SDA changing while SCL is high starts or ends a transfer.
        let mut clock = self.edges(now).peekable();
        let mut data = sda.edges(now).peekable();
        let mut scl = self.states[0].1;
        let mut active = false;
        let mut address = None;
        let (mut bits, mut byte) = (0, 0u8);
        while clock.peek().is_some() || data.peek().is_some() {
            if data
                .peek()
                .is_some_and(|d| clock.peek().is_none_or(|c| d.0 < c.0))
            {
                let (t, level) = data.next().unwrap();
                // START/STOP require SCL high on both sides. A controller
                // may put out its next data bit in the same store as SCL falls.
                if level.is_none() || (scl == Some(true) && self.before(t) == Some(true)) {
                    active = level == Some(false) && sda.before(t) == Some(true);
                    address = None;
                    (bits, byte) = (0, 0);
                }
                continue;
            }
            let (t, level) = clock.next().unwrap();
            scl = level;
            if level.is_none() {
                active = false;
            }
            if !active || level != Some(true) {
                continue;
            }
            let Some(bit) = sda.before(t) else {
                active = false;
                continue;
            };
            if bits < 8 {
                byte = (byte << 1) | u8::from(bit);
                bits += 1;
            } else {
                let is_address = address.is_none();
                let header = *address.get_or_insert(byte);
                out.push(I2cByte {
                    bus: self.bus.clone(),
                    t_ps: t,
                    address: header >> 1,
                    read: header & 1 == 1,
                    is_address,
                    byte,
                    ack: !bit,
                });
                (bits, byte) = (0, 0);
            }
        }
    }

    fn pwm(&self, now: u64) -> Option<PwmCycle> {
        let mut rise = None;
        let mut fall = None;
        let mut cycle = None;
        for (t, level) in self.edges(now) {
            match level {
                Some(true) => {
                    if let (Some(r), Some(f)) = (rise, fall) {
                        cycle = Some(PwmCycle {
                            bus: self.bus.clone(),
                            t_ps: t,
                            period_ps: t - r,
                            high_ps: f - r,
                        });
                    }
                    rise = Some(t);
                    fall = None;
                }
                Some(false) => fall = Some(t),
                None => rise = None,
            }
        }
        cycle
    }
}

impl World {
    /// Read a node's complete retained history without consuming analyzer or
    /// net events. Without a clock, output times cannot be established.
    pub fn node_report(&self, id: &str) -> Option<WorldNodeReport> {
        let machine = self.machines.get(id)?;
        let (gpio_transitions, gpio_truncated) = self
            .node_hz(id)
            .map_or_else(|| (Vec::new(), true), |hz| machine.gpio_transitions(hz));
        Some(WorldNodeReport {
            gpio_transitions,
            gpio_truncated,
            motors: machine.motor_snapshots(),
        })
    }

    /// Decode recent observations up to the last completed world boundary.
    pub fn world_signal_report(&self) -> WorldSignalReport {
        let mut report = WorldSignalReport {
            nodes: self
                .machines
                .keys()
                .map(|id| (id.clone(), self.node_report(id).expect("world node")))
                .collect(),
            ..Default::default()
        };
        report
            .analog
            .extend(self.analog_links.iter().map(|link| link.last.clone()));
        let Some(gpio) = &self.gpio else {
            return report;
        };
        let now = self.round.now_ps;
        for wire in gpio.traces.iter().flatten() {
            report.truncated |= wire.truncated;
            let bus = || gpio.traces.iter().flatten().filter(|w| w.bus == wire.bus);
            let find = |role| bus().find(|w| w.role == role);
            match wire.role {
                WireRole::Sck => {
                    let data = [find(WireRole::Mosi), find(WireRole::Miso)];
                    for cs in bus().filter(|w| w.role == WireRole::Cs) {
                        wire.spi(cs, data, now, &mut report.spi);
                    }
                }
                WireRole::Scl => {
                    if let Some(sda) = find(WireRole::Sda) {
                        wire.i2c(sda, now, &mut report.i2c);
                    }
                }
                WireRole::Pwm => report.pwm.extend(wire.pwm(now)),
                _ => {}
            }
        }
        report.spi.sort_by_key(|e| e.t_ps);
        report.i2c.sort_by_key(|e| e.t_ps);
        report
    }
}
