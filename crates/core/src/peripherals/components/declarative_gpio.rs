// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

//! The **`gpio_device` primitive** — a part whose whole interface is pins.
//!
//! What it covers
//! ==============
//! The family a register map cannot reach at all: a bit-banged protocol the MCU
//! clocks by hand (HX711, TM1637), a part that answers a pin with a pin, a
//! button with logic behind it. Before this, each was a hand-written Rust model
//! with its own service pass and its own `Vec` on the bus. With it, such a part
//! is a YAML file: `pins:` are the pads the MCU drives and this device observes,
//! `outputs:` are the pads this device drives, `timers:` give it its own clock,
//! and [`rules`](labwired_config::Rule) tie them together.
//!
//! It is one [`BusResidentDevice`] that owns one
//! [`RuleMachine`](super::rule_machine::RuleMachine), so it joins the SAME
//! resident service pass and reaches its pads through the narrowed [`DevicePins`]
//! port. Finite schedules also expose their next deadline through the resident
//! interface, independently of host sampling and timer advancement.
//!
//! Its clock
//! =========
//! Pin-only parts are not on a data bus, so nothing hands them microseconds.
//! They get device time the way every other self-timed resident device does:
//! from the simulated cycle count and the system's `cpu_hz`, converted here and
//! carried with a remainder so a slow tick rate does not quietly lose time. That
//! is the same derived clock Phase A gave the bus devices, and it carries the
//! same fidelity note — a PLL reconfiguration is not tracked.
//!
//! Scheduled GPIO behavior
//! =======================
//! GPIO rules also express stimulus-driven phase walks with optional
//! cycle-quantized timers. Finite exact or peripheral-grid edge schedules encode
//! DHT response frames and HC-SR04 echo windows without part-specific runtime code.

use std::collections::BTreeMap;

use anyhow::{anyhow, Context, Result};
use labwired_config::{DeviceDescriptor, Event, PinEdge};

use self::bus_frame_trace::PanelBusTrace;
use super::declarative_artifact::CompiledArtifact;
use super::declarative_regs::{apply_timing_action, TimerBank};
use super::gpio_schedule::ScheduleBank;
use super::rule_machine::{PinOnlyCtx, RuleMachine};
use crate::bus::{BusResidentDevice, DevicePins};
use crate::sim_input::{InputChannel, SimInput, SimInputError};

/// One pad this device watches or drives, resolved to `(address, bit)` at
/// attach. The role name is what a rule says; the address is what the bus needs.
#[derive(Debug, Clone)]
pub struct BoundPin {
    /// Descriptor role name (`SCK`, `DOUT`).
    pub role: String,
    /// Resolved register address — ODR for an observed pin, IDR for a driven one.
    pub addr: u64,
    pub bit: u8,
}

impl BoundPin {
    fn drive(
        &self,
        pins: &mut dyn DevicePins,
        driver: &str,
        level: bool,
        write_idr: bool,
        strength: crate::pins::DriveStrength,
    ) -> bool {
        let accepted = pins.present_pad_bit(self.addr, self.bit, driver, level, strength);
        if write_idr {
            pins.drive_idr_bit(self.addr, self.bit, level);
        }
        accepted
    }
}

#[derive(Debug)]
struct Oscillator {
    output: String,
    enable: Option<labwired_config::expr::Expr>,
    frequency_mhz: labwired_config::expr::Expr,
    frequency_divisor: Option<labwired_config::expr::Expr>,
    initial_level: bool,
    half_period_cycles: Option<u64>,
    level: bool,
    next_toggle: Option<u64>,
}

fn parse_osc_expr(field: &str, src: &str) -> Result<labwired_config::expr::Expr> {
    labwired_config::expr::Expr::parse(src)
        .map_err(|e| anyhow!("behavior.oscillators {field}: {e} — in `{src}`"))
}

impl Oscillator {
    fn from_spec(spec: &labwired_config::GpioOscillatorSpec) -> Result<Self> {
        let opt = |f, s: &Option<String>| s.as_deref().map(|v| parse_osc_expr(f, v)).transpose();
        Ok(Self {
            output: spec.output.clone(),
            enable: opt("enable", &spec.enable)?,
            frequency_mhz: parse_osc_expr("frequency_mhz", &spec.frequency_mhz)?,
            frequency_divisor: opt("frequency_divisor", &spec.frequency_divisor)?,
            initial_level: spec.initial_level,
            half_period_cycles: None,
            level: spec.initial_level,
            next_toggle: None,
        })
    }
}

/// A pins-only declarative device.
#[derive(Debug)]
pub struct DeclarativeGpioDevice {
    id: String,
    descriptor_type: String,
    machine: RuleMachine,
    grid_eligible: bool,
    seed_input_clamp: bool,
    schedules: BTreeMap<String, labwired_config::GpioScheduleSpec>,
    schedule_bank: ScheduleBank,
    schedule_fault: Option<String>,
    pin_sampling: BTreeMap<String, labwired_config::PinSampling>,
    observed_since: Vec<Option<u64>>,
    preceding_hold: Vec<Option<u64>>,
    sensor_levels: BTreeMap<String, bool>,
    expr_precision: BTreeMap<String, labwired_config::InputPrecision>,
    /// The part's own timers — the SAME [`TimerBank`] the bus devices use, so a
    /// pins-only part's clock is not a second implementation that can drift.
    /// A pins-only part has no register file, so a timer's `on_fire:` actions
    /// have nowhere to land and are dropped; what a rule listens for is the
    /// `timer:` EVENT, which is the whole point of a timer here.
    timers: TimerBank,
    /// Pads the MCU drives and this device observes (ODR).
    observed: Vec<BoundPin>,
    /// Event baseline, optionally seeded by the descriptor before first service.
    last_seen: Vec<Option<bool>>,
    /// Declared fallback for unreadable pads, resolved once at construction.
    observed_defaults: Vec<bool>,
    /// Last physical output levels, distinct from queued rule transitions.
    last_driven: Vec<Option<bool>>,
    settle_outputs: bool,
    /// Opts in to the ordered contact pass and names the input that can
    /// request the first reassertion directly, including without a bus.
    redrive_on_first_input: Option<String>,
    first_input_redrive_pending: bool,
    redrive_outputs: bool,
    /// Which pads moved in the store currently being serviced. Written in
    /// phase 1 and consumed in phase 3, so the per-pad events are raised from
    /// the SAME snapshot the simultaneous-pad event saw rather than from a
    /// second read of the pads.
    last_changed: Vec<bool>,
    /// Pads this device drives (IDR + the external-world seam).
    driven: Vec<BoundPin>,
    /// Measurement slots in engineering units, keyed by input-channel key.
    slots: BTreeMap<String, f64>,
    /// Per-channel `expr_scale` — the counts per engineering unit a rule's
    /// `input()` sees. See [`labwired_config::InputSpec::expr_scale`].
    expr_scale: BTreeMap<String, f64>,
    channels: std::borrow::Cow<'static, [InputChannel]>,
    exposed_channels: Option<Vec<InputChannel>>,
    cpu_hz: u64,
    cycle_timers: bool,
    input_timer_start_on_service: bool,
    pending_input_timers: BTreeMap<String, (bool, Option<u64>)>,
    elapsed_cycles: u64,
    start_pending: bool,
    /// Simulated cycle at the previous service, for the derived clock.
    last_cycle: Option<u64>,
    /// Remainder of cycles × 1,000,000 divided by cpu_hz. Retaining this
    /// rational numerator prevents drift at fractional and sub-MHz clocks.
    cycle_remainder: u64,
    /// Device time in µs, derived from cycles above.
    elapsed_us: u64,
    /// What this part SHOWS, declared rather than coded. `None` for a part that
    /// shows nothing, which is every `gpio_device` written before the
    /// `artifact:` key existed. See
    /// [`CompiledArtifact`](super::declarative_artifact::CompiledArtifact).
    artifact: Option<CompiledArtifact>,
    /// Whether any rule listens for the simultaneous-pad event, so the sampler
    /// skips building the changed-pad list when nothing would read it.
    listens_for_pin_sets: bool,
    /// Scratch for the pads that moved in the store being serviced, reused
    /// across passes so the write path allocates nothing per store.
    moved: Vec<String>,
    /// **Whether the module's supply pins are connected in the design.**
    ///
    /// The same key, the same asymmetry and the same reason as on the SPI
    /// primitive — ABSENT MEANS POWERED. A TM1637 module wired SCK/DIO and
    /// nothing else decodes perfectly here and is dark on a bench; the gate is
    /// in [`Self::service`], so an unpowered part observes no pad, runs no rule
    /// and drives no output, and its RAM stays at its power-on value BY
    /// CONSTRUCTION rather than being blanked at readback.
    powered: bool,
    /// Passive contacts act on the external pad, never through an MMIO write.
    passive: bool,
    /// `behavior.open_levels` as declared, held until `Start` has seeded the
    /// config vars and inputs its expressions read, then resolved into
    /// [`Self::open_levels`].
    open_level_specs: BTreeMap<String, String>,
    /// Per driven role, the level this part presents while its contact is OPEN —
    /// the harness pull level. Evaluated from `behavior.open_levels` once after
    /// the `Start` pass; see [`Self::claim_strength`].
    open_levels: BTreeMap<String, bool>,
    /// Output-register addresses this device must be serviced on SYNCHRONOUSLY,
    /// from the MMIO write hook rather than the peripheral tick. Non-empty when
    /// a rule listens for a pin EDGE — see
    /// [`BusResidentDevice::edge_service_addrs`].
    edge_addrs: Vec<u64>,
    /// Framed-bus + panel history, attached when the descriptor declares
    /// `artifact.trace` (see [`PanelBusTrace`]). Absent ⇒ no recorder, no cost.
    bus_trace: Option<PanelBusTrace>,
    /// Free-running square waves (`behavior.oscillators`).
    oscillators: Vec<Oscillator>,
    oscillator_revision: u64,
    /// A part whose ONLY clock is its own timers: it observes no pad, owns no
    /// schedule, oscillator or open-drain net, so nothing but a timer deadline
    /// (or a just-received stimulus) can change what a service pass does. Such
    /// a part is serviced at its next deadline instead of on every tick.
    deadline_serviced: bool,
    /// Cycle at which a deadline-serviced part first saw something to anchor
    /// (see [`Self::anchoring`]). The tick walk anchors on the FIRST tick after
    /// it, so the deadline is the cycle after this one.
    input_stamp: Option<u64>,
}

impl DeclarativeGpioDevice {
    /// Build from a descriptor whose pins have already been resolved to pads.
    pub fn new(
        id: String,
        descriptor: &DeviceDescriptor,
        observed: Vec<BoundPin>,
        driven: Vec<BoundPin>,
        cpu_hz: u64,
        channels: std::borrow::Cow<'static, [InputChannel]>,
    ) -> Result<Self> {
        let mut machine = RuleMachine::from_behavior(&descriptor.behavior)?.ok_or_else(|| {
            anyhow!(
                "gpio_device '{}' declares no rules, timers or outputs — a pins-only part with \
                 no behaviour would attach, answer nothing, and look like a working device",
                descriptor.r#type
            )
        })?;
        let mut slots = BTreeMap::new();
        let mut expr_scale = BTreeMap::new();
        let mut expr_precision = BTreeMap::new();
        if let Some(meta) = &descriptor.metadata {
            for input in &meta.inputs {
                slots.insert(input.key.clone(), input.default.unwrap_or(0.0));
                expr_precision.insert(input.key.clone(), input.expr_precision);
                if let Some(scale) = input.expr_scale {
                    expr_scale.insert(input.key.clone(), scale);
                }
            }
        }
        // A part whose rules listen for an EDGE is clocked by firmware, not by
        // the tick: it must be serviced from the write hook or it samples pad
        // LEVELS and misses the transitions between them. A part whose rules
        // only listen for timers and stimuli stays tick-driven and costs the
        // write path the `is_empty()` check and nothing else.
        // ⚠️ BOTH pad events count. A part whose ONLY pad rule is
        // `on: { pins: [...] }` is every bit as firmware-clocked as one using
        // `on: { pin: X }`; leaving it off this list would leave it serviced
        // only on the tick, which for a bit-banged protocol delivers one edge
        // per tick interval or none at all.
        let edge_driven = descriptor
            .behavior
            .rules
            .iter()
            .any(|r| matches!(r.on, Event::Pin { .. } | Event::Pins { .. }))
            // An oscillator's enable and frequency read the observed pads.
            || !descriptor.behavior.oscillators.is_empty();
        let edge_addrs: Vec<u64> = if edge_driven {
            let mut addrs: Vec<u64> = observed.iter().map(|p| p.addr).collect();
            addrs.sort_unstable();
            addrs.dedup();
            addrs
        } else {
            Vec::new()
        };
        let mut initial_levels = descriptor.behavior.pin_defaults.clone();
        for schedule in descriptor.behavior.schedules.values() {
            initial_levels
                .entry(schedule.output.clone())
                .or_insert(schedule.idle);
        }
        for pin in &driven {
            if let Some(level) = initial_levels.get(&pin.role) {
                machine.drive_pin(&pin.role, *level);
            }
        }
        let cycle_timers =
            descriptor.behavior.timer_clock == labwired_config::GpioTimerClock::CyclesFloor;
        let listens_for_pin_sets = machine.listens_for_pin_sets();
        let deadline_serviced = !descriptor.behavior.timers.is_empty()
            && observed.is_empty()
            && descriptor.behavior.schedules.is_empty()
            && descriptor.behavior.oscillators.is_empty()
            && descriptor.behavior.pin_sampling.is_empty()
            && descriptor.behavior.redrive_on_first_input.is_none()
            && descriptor.behavior.artifact.is_none();
        let artifact = CompiledArtifact::from_descriptor(descriptor)?;
        let oscillators = descriptor
            .behavior
            .oscillators
            .iter()
            .map(Oscillator::from_spec)
            .collect::<Result<Vec<_>>>()?;
        let bus_trace = artifact.as_ref().and_then(|a| {
            let font = a.font();
            a.trace().map(|trace| {
                let decode = match font {
                    labwired_config::ArtifactFont::SevenSegment => Some(
                        super::declarative_segment_display::decode_seven_segment as fn(u8) -> char,
                    ),
                    labwired_config::ArtifactFont::None => None,
                };
                PanelBusTrace::new(trace.clone(), decode)
            })
        });
        Ok(Self {
            id,
            descriptor_type: descriptor.r#type.clone(),
            powered: true,
            passive: descriptor.behavior.passive,
            open_level_specs: descriptor.behavior.open_levels.clone(),
            open_levels: BTreeMap::new(),
            artifact,
            bus_trace,
            listens_for_pin_sets,
            moved: Vec::new(),
            seed_input_clamp: descriptor.behavior.seed_input_clamp,
            // Start fires at attach. Pin and input rules are clocked by the
            // guest or host. Open-drain matrix parts still need the tick.
            grid_eligible: descriptor.behavior.timers.is_empty()
                && descriptor.behavior.rules.iter().all(|r| {
                    matches!(
                        r.on,
                        Event::Start | Event::Pin { .. } | Event::Pins { .. } | Event::Input { .. }
                    )
                }),
            schedules: descriptor.behavior.schedules.clone(),
            schedule_bank: ScheduleBank::default(),
            schedule_fault: None,
            pin_sampling: descriptor.behavior.pin_sampling.clone(),
            observed_since: vec![None; observed.len()],
            preceding_hold: vec![None; observed.len()],
            sensor_levels: initial_levels,
            expr_precision,
            machine,
            timers: if cycle_timers {
                TimerBank::new_cycles(&descriptor.behavior.timers, cpu_hz)
            } else {
                TimerBank::new(&descriptor.behavior.timers)
            },
            cycle_timers,
            input_timer_start_on_service: descriptor.behavior.input_timer_start_on_service,
            pending_input_timers: BTreeMap::new(),
            elapsed_cycles: 0,
            last_seen: observed
                .iter()
                .map(|p| {
                    if !descriptor.behavior.schedules.is_empty()
                        || descriptor.behavior.pin_sampling.get(&p.role)
                            == Some(&labwired_config::PinSampling::OpenDrainRelease)
                    {
                        Some(
                            descriptor
                                .behavior
                                .pin_defaults
                                .get(&p.role)
                                .copied()
                                .unwrap_or(false),
                        )
                    } else {
                        None
                    }
                })
                .collect(),
            observed_defaults: observed
                .iter()
                .map(|p| {
                    descriptor
                        .behavior
                        .pin_defaults
                        .get(&p.role)
                        .or_else(|| {
                            p.role
                                .split_once('[')
                                .and_then(|(group, _)| descriptor.behavior.pin_defaults.get(group))
                        })
                        .copied()
                        .unwrap_or(false)
                })
                .collect(),
            last_driven: vec![None; driven.len()],
            settle_outputs: descriptor.behavior.output_update
                == labwired_config::GpioOutputUpdate::FinalLevel,
            redrive_on_first_input: descriptor.behavior.redrive_on_first_input.clone(),
            first_input_redrive_pending: descriptor.behavior.redrive_on_first_input.is_some(),
            redrive_outputs: false,
            last_changed: vec![false; observed.len()],
            observed,
            driven,
            edge_addrs,
            slots,
            expr_scale,
            channels,
            exposed_channels: None,
            cpu_hz: cpu_hz.max(1),
            start_pending: descriptor
                .behavior
                .rules
                .iter()
                .any(|rule| rule.on == Event::Start),
            last_cycle: None,
            cycle_remainder: 0,
            elapsed_us: 0,
            oscillators,
            oscillator_revision: 0,
            deadline_serviced,
            input_stamp: None,
        })
    }

    /// Declare whether the module's supply is connected. Only ever called with
    /// `false`, from attach, when the compiled manifest explicitly says the
    /// supply pins are on no net. See the `powered` field.
    pub fn with_powered(mut self, powered: bool) -> Self {
        self.powered = powered;
        self
    }

    /// Fix the level of pads the placement straps to a supply or ground rail.
    /// Such a pad has no MCU register behind it, so it is never sampled and
    /// never raises an edge; `pin()` reads the rail level for the whole run.
    pub fn with_tied_levels(mut self, tied: &[(String, bool)]) -> Self {
        for (role, level) in tied {
            self.machine.set_observed_level(role, *level);
        }
        self
    }

    /// Restrict host discovery and stimulus to a subset of declared inputs.
    /// Rules and placement values still see every declared input.
    pub fn with_exposed_inputs(mut self, keys: &[&str]) -> Result<Self> {
        for key in keys {
            anyhow::ensure!(
                self.channels.iter().any(|channel| channel.key == *key),
                "gpio_device '{}' (model '{}') cannot expose unknown input '{key}'",
                self.id,
                self.descriptor_type
            );
        }
        self.exposed_channels = Some(
            self.channels
                .iter()
                .filter(|channel| keys.contains(&channel.key.as_ref()))
                .cloned()
                .collect(),
        );
        Ok(self)
    }

    /// True when the module has a supply. See the `powered` field.
    pub fn powered(&self) -> bool {
        self.powered
    }

    /// Seed a measurement slot from a `config:` override, like every other
    /// declarative primitive does.
    ///
    /// Seeds are deliberately keyed by every *declared* input, not by the
    /// exposed subset: rules and placement config legitimately seed channels
    /// that host discovery must not offer (a contact's closed vocabulary is
    /// seeded through its own model). `with_exposed_inputs` therefore gates
    /// host discovery and stimulus only — it is not a write barrier.
    pub fn seed_input(&mut self, key: &str, value: f64) {
        if self.channels.iter().any(|c| c.key == key) {
            let channel = self.channels.iter().find(|c| c.key == key).unwrap();
            self.slots.insert(
                key.to_string(),
                if self.seed_input_clamp {
                    value.clamp(channel.min, channel.max)
                } else {
                    value
                },
            );
        }
    }

    pub fn input_value(&self, key: &str) -> Option<f64> {
        self.slots.get(key).copied()
    }
    pub fn cpu_hz(&self) -> u64 {
        self.cpu_hz
    }
    /// Most recent rejected schedule emission, retaining the preceding waveform.
    pub fn schedule_fault(&self) -> Option<&str> {
        self.schedule_fault.as_deref()
    }

    fn drain_schedule_requests(&mut self, now: u64) {
        for request in self.machine.take_schedule_requests() {
            match request {
                super::rule_machine::ScheduleRequest::Emit {
                    name,
                    values,
                    inputs,
                } => {
                    if let Some(spec) = self.schedules.get(&name) {
                        // Invalid dynamic values leave the previous generation intact.
                        self.schedule_fault = self
                            .schedule_bank
                            .emit(&name, spec, &values, &inputs, self.cpu_hz, now)
                            .err()
                            .map(|error| format!("schedule '{name}': {error:#}"));
                    }
                }
                super::rule_machine::ScheduleRequest::Cancel { name } => {
                    if let Some(spec) = self.schedules.get(&name) {
                        self.schedule_bank.cancel(&name, spec, now);
                    }
                }
            }
        }
    }

    fn drive_output(
        &mut self,
        pins: &mut dyn DevicePins,
        role: &str,
        sensor_level: bool,
        allow_legacy_idr_write: bool,
    ) -> bool {
        self.sensor_levels.insert(role.to_string(), sensor_level);
        let Some(i) = self.driven.iter().position(|p| p.role == role) else {
            return true;
        };
        let mut level = sensor_level;
        if self.pin_sampling.get(role) == Some(&labwired_config::PinSampling::OpenDrainRelease) {
            if let Some(j) = self.observed.iter().position(|p| p.role == role) {
                level &= self
                    .machine
                    .observed_level(role)
                    .or(self.last_seen[j])
                    .unwrap_or(self.observed_defaults[j]);
            }
        }
        if self.last_driven[i] == Some(level) {
            return true;
        }
        let legacy_idr_write = allow_legacy_idr_write && !self.passive;
        let strength = self.claim_strength(role, level);
        let accepted = self.driven[i].drive(pins, &self.id, level, legacy_idr_write, strength);
        if accepted || legacy_idr_write {
            self.last_driven[i] = Some(level);
        }
        accepted
    }

    /// The strength with which this part claims `level` on `role`.
    ///
    /// A part with an output stage forces every level it drives
    /// ([`DriveStrength::Hard`]). A passive part (`passive: true`) is a
    /// two-terminal contact with no drive of its own, so exactly one of its two
    /// levels is a real connection to a rail and the other is the level the pad
    /// shows while its contact is OPEN — the harness pull, which any closed
    /// contact sharing that pad must win against
    /// ([`DriveStrength::Resting`]).
    ///
    /// Which level is which is a property of the part, so the descriptor states
    /// it once in `behavior.open_levels` (role → level its open contact
    /// presents). It is deliberately NOT derived from the level a role happens
    /// to present at `Start`: a normally-closed contact STARTS closed, so its
    /// start level is the connection it holds against the pull, and reading that
    /// as a resting claim inverts the arbitration for the one contact shape that
    /// needs it most. See `open_levels`.
    fn claim_strength(&self, role: &str, level: bool) -> crate::pins::DriveStrength {
        if self.passive && self.open_levels.get(role) == Some(&level) {
            crate::pins::DriveStrength::Resting
        } else {
            crate::pins::DriveStrength::Hard
        }
    }

    pub(crate) fn seed_config_bools(
        &mut self,
        descriptor: &DeviceDescriptor,
        config_bool: impl Fn(&str) -> Option<bool>,
    ) {
        for (var, key) in &descriptor.behavior.config_bool_vars {
            if let Some(value) = config_bool(key) {
                self.machine.set_var(var, i64::from(value));
            }
        }
    }

    /// Run startup rules once, after placement values and bound pads are ready.
    pub(crate) fn initialize(&mut self, pins: &mut dyn DevicePins, now: u64) -> Result<()> {
        if !self.powered || !std::mem::take(&mut self.start_pending) {
            return Ok(());
        }
        // Give Start a complete pin snapshot while leaving edge and pin-set
        // detection to the first service pass.
        for i in 0..self.observed.len() {
            self.sample_observed_level(pins, i);
        }
        self.last_cycle = Some(now);
        self.fire(Event::Start);
        self.drain_timer_requests();
        self.drain_schedule_requests(now);
        // Resolve the level each role presents while its contact is OPEN — the
        // harness pull it must yield from, which `claim_strength` needs before
        // the `Start` outputs are presented. Both packs state the actuator starts
        // released, so `Start` has just put every input and config var in the
        // state these expressions describe. See `behavior.open_levels`.
        if self.passive && !self.open_level_specs.is_empty() {
            let specs = std::mem::take(&mut self.open_level_specs);
            let mut resolved = BTreeMap::new();
            for (role, src) in &specs {
                let expr = labwired_config::expr::Expr::parse(src).map_err(|e| {
                    anyhow!(
                        "gpio_device '{}' behavior.open_levels.{role}: {e} — in `{src}`",
                        self.id
                    )
                })?;
                let ctx = PinOnlyCtx {
                    slots: &mut self.slots,
                    expr_scale: &self.expr_scale,
                    expr_precision: &self.expr_precision,
                };
                resolved.insert(role.clone(), self.machine.eval_expr(&expr, &ctx) != 0);
            }
            self.open_levels = resolved;
        }
        for (role, level) in self.take_pin_drives(false) {
            anyhow::ensure!(
                self.drive_output(pins, &role, level, false),
                "gpio_device '{}' output '{role}' could not be driven as a GPIO input",
                self.id,
            );
        }
        Ok(())
    }

    fn sample_observed_level(&mut self, pins: &dyn DevicePins, i: usize) -> bool {
        // Unreadable pads use the descriptor's pull level, low by default.
        let pin = &self.observed[i];
        let level = match self
            .pin_sampling
            .get(&pin.role)
            .copied()
            .unwrap_or_default()
        {
            labwired_config::PinSampling::OpenDrainRelease => {
                pins.released_output_bit(pin.addr, pin.bit)
            }
            labwired_config::PinSampling::PadOrOutput => pins
                .pad_bit(pin.addr, pin.bit)
                .or_else(|| pins.output_bit(pin.addr, pin.bit)),
            labwired_config::PinSampling::Output => pins.output_bit(pin.addr, pin.bit),
        }
        .unwrap_or(self.observed_defaults[i]);
        self.machine.set_observed_level(&pin.role, level);
        level
    }

    fn take_pin_drives(&mut self, redrive: bool) -> Vec<(String, bool)> {
        let mut pending = self.machine.take_pin_drives();
        if redrive {
            // Rule actions queue transitions only. Include steady outputs and
            // bypass the physical delivery cache for this one service pass.
            self.last_driven.fill(None);
            for pin in &self.driven {
                if pending.iter().any(|(role, _)| *role == pin.role) {
                    continue;
                }
                if let Some(level) = self.machine.pin_level(&pin.role) {
                    pending.push((pin.role.clone(), level));
                }
            }
        }
        if !self.settle_outputs {
            return pending;
        }
        // Combinational outputs settle to the last level per bound role in
        // wiring order. Protocol devices retain every transition.
        self.driven
            .iter()
            .filter_map(|pin| {
                pending
                    .iter()
                    .rev()
                    .find(|(role, _)| *role == pin.role)
                    .cloned()
            })
            .collect()
    }

    fn drive_pending_outputs(&mut self, pins: &mut dyn DevicePins) {
        let redrive = std::mem::take(&mut self.redrive_outputs);
        for (role, level) in self.take_pin_drives(redrive) {
            self.drive_output(pins, &role, level, true);
        }
    }

    fn samples_open_drain(&self) -> bool {
        self.pin_sampling
            .values()
            .any(|s| *s == labwired_config::PinSampling::OpenDrainRelease)
    }

    /// Read-only view of the rule machine, for tests and diagnostics.
    pub fn rule_machine(&self) -> &RuleMachine {
        &self.machine
    }

    fn fire(&mut self, event: Event) {
        let mut ctx = PinOnlyCtx {
            slots: &mut self.slots,
            expr_scale: &self.expr_scale,
            expr_precision: &self.expr_precision,
        };
        self.machine.fire(&event, 0, &mut ctx);
    }

    /// Derive rational microseconds without truncating fractional MHz clocks.
    fn advance_clock(&mut self, now: u64) {
        let delta = self
            .last_cycle
            .replace(now)
            .map_or(0, |previous| now.saturating_sub(previous));
        self.elapsed_cycles = self.elapsed_cycles.saturating_add(delta);
        let total = self.cycle_remainder as u128 + delta as u128 * 1_000_000;
        let us = (total / self.cpu_hz as u128).min(u64::MAX as u128) as u64;
        self.cycle_remainder = (total % self.cpu_hz as u128) as u64;
        self.elapsed_us = self.elapsed_us.saturating_add(us);
        self.machine.advance_time_us(us);
        // Input has no current-cycle argument. Delay these requests until the
        // clock reaches this serviced tick, before considering old deadlines.
        let timer_now = if self.cycle_timers {
            self.elapsed_cycles
        } else {
            self.elapsed_us
        };
        for (name, (start, after_us)) in std::mem::take(&mut self.pending_input_timers) {
            if start {
                let delay = self.after_us_to_timer_units(after_us);
                self.timers.start_named_after(&name, timer_now, delay);
            } else {
                self.timers.stop_named(&name);
            }
        }
        if self.cycle_timers {
            // Bounded replay, retaining overdue deadlines for the next pass.
            // Rules may stop a completed walk immediately, before another due
            // event is generated; large idle gaps therefore cost no work.
            for _ in 0..65_536 {
                let Some((name, _)) = self.timers.pop_due(timer_now) else {
                    break;
                };
                self.fire(Event::Timer { name });
                self.drain_timer_requests();
            }
        } else if us != 0 && !self.timers.is_empty() {
            let mut registers = std::collections::HashMap::new();
            for (name, actions) in self.timers.due_by_timer(self.elapsed_us) {
                for action in &actions {
                    apply_timing_action(action, &mut registers);
                }
                self.fire(Event::Timer { name });
            }
            self.drain_timer_requests();
        }
    }

    fn sync_oscillators(&mut self, pins: &mut dyn DevicePins, now: u64) {
        for i in 0..self.oscillators.len() {
            let ctx = PinOnlyCtx {
                slots: &mut self.slots,
                expr_scale: &self.expr_scale,
                expr_precision: &self.expr_precision,
            };
            let osc = &self.oscillators[i];
            let enabled = osc
                .enable
                .as_ref()
                .is_none_or(|e| self.machine.eval_expr(e, &ctx) != 0);
            let half = enabled
                .then(|| {
                    let mhz = self.machine.eval_expr(&osc.frequency_mhz, &ctx);
                    let div = osc
                        .frequency_divisor
                        .as_ref()
                        .map_or(1, |e| self.machine.eval_expr(e, &ctx));
                    (mhz > 0 && div > 0).then(|| {
                        let hz = mhz as f64 / (div as f64 * 1000.0);
                        ((self.cpu_hz as f64) / (2.0 * hz)).round().max(1.0) as u64
                    })
                })
                .flatten();
            let role = osc.output.clone();
            if half == osc.half_period_cycles && (half.is_some() || osc.next_toggle.is_none()) {
                if osc.next_toggle.is_some() {
                    let level = osc.level;
                    self.drive_output(pins, &role, level, true);
                }
                continue;
            }
            self.oscillator_revision = self.oscillator_revision.wrapping_add(1);
            let driven_idx = self.driven.iter().position(|p| p.role == role);
            if let Some(idx) = driven_idx {
                self.last_driven[idx] = None;
            }
            let osc = &mut self.oscillators[i];
            osc.half_period_cycles = half;
            osc.next_toggle = half.and_then(|period| now.checked_add(period));
            if half.is_some() {
                let level = osc.initial_level;
                osc.level = level;
                self.machine.set_scheduled_pin_level(&role, level);
                self.drive_output(pins, &role, level, true);
            } else if let Some(idx) = driven_idx {
                let pin = &self.driven[idx];
                pins.release_pad_bit(pin.addr, pin.bit, &self.id);
            }
        }
    }

    fn service_schedule_bank(&mut self, pins: &mut dyn DevicePins, now: u64, interval: u64) {
        for (role, level) in self.schedule_bank.service(now, interval) {
            self.machine.set_scheduled_pin_level(&role, level);
            self.drive_output(pins, &role, level, true);
        }
    }

    /// A deadline-serviced part still owes the walk's first tick (which anchors
    /// its derived clock and presents its pad defaults) or the first tick after
    /// a stimulus (which anchors the timers that stimulus queued).
    fn anchoring(&self) -> bool {
        self.last_cycle.is_none() || !self.pending_input_timers.is_empty()
    }

    /// The cycle at which a deadline-serviced part next has work: the tick
    /// after it first saw something to anchor, otherwise its earliest armed
    /// timer converted from the part's own clock to cycles. Earlier than the
    /// exact cycle is harmless (service is delta-based and fires only what is
    /// due), later is not, so conversions round down.
    fn next_timer_service_cycle(&self, now: u64) -> Option<u64> {
        if self.anchoring() {
            return Some(self.input_stamp.unwrap_or(now).saturating_add(1));
        }
        let deadline = self.timers.next_deadline_at_or_before(u64::MAX)?;
        let last = self.last_cycle?;
        let cycles = if self.cycle_timers {
            deadline.saturating_sub(self.elapsed_cycles)
        } else {
            let need_us = deadline.saturating_sub(self.elapsed_us) as u128;
            (need_us * self.cpu_hz.max(1) as u128)
                .saturating_sub(self.cycle_remainder as u128)
                .div_euclid(1_000_000)
                .min(u64::MAX as u128) as u64
        };
        Some(last.saturating_add(cycles))
    }

    fn after_us_to_timer_units(&self, after_us: Option<u64>) -> Option<u64> {
        after_us.map(|us| match (self.cycle_timers, us) {
            (true, 0) => 0,
            (true, _) => ((us as u128 * self.cpu_hz.max(1) as u128) / 1_000_000)
                .clamp(1, u64::MAX as u128) as u64,
            (false, _) => us,
        })
    }

    /// Apply whatever `timer:` actions the rules queued to the bank.
    fn drain_timer_requests(&mut self) {
        let requests = self.machine.take_timer_requests();
        for (name, start, after_us) in requests {
            if start {
                let delay = self.after_us_to_timer_units(after_us);
                self.timers.start_named_after(
                    &name,
                    if self.cycle_timers {
                        self.elapsed_cycles
                    } else {
                        self.elapsed_us
                    },
                    delay,
                );
            } else {
                self.timers.stop_named(&name);
            }
        }
    }
}

impl BusResidentDevice for DeclarativeGpioDevice {
    /// One pass: sample the observed pads and raise an edge event for each
    /// change, advance the device's own clock (firing due timers), then put
    /// whatever the rules queued onto the driven pads.
    ///
    /// Sampling comes FIRST and driving LAST so a rule that answers an edge
    /// with a level change has that level on the pad in the same tick the edge
    /// arrived — which is what a bit-banged read loop expects: clock high, read
    /// the data line.
    fn service(&mut self, pins: &mut dyn DevicePins, now: u64) {
        // THE SUPPLY GATE. One return, ahead of every phase: no sampling, no
        // events, no clock, no pad drive. Placing it here rather than on the
        // artifact is what makes an unpowered part's RAM stay at its power-on
        // value instead of being blanked at report time — the same argument the
        // hand-written MAX7219 made for putting its gate in `transfer`.
        if !self.powered {
            return;
        }
        // ── PHASE 1: resample EVERY observed pad, raise nothing ────────────
        //
        // ⚠️ THE TWO PHASES ARE THE WHOLE SIMULTANEOUS-PAD FIX, AND THE ORDER
        // IS THE ARGUMENT. One MMIO store can move several pads at once — a
        // BSRR write sets CLK and clears DIO in a single instruction — and this
        // pass is called ONCE for that store. Sampling a pad and raising its
        // event before the next pad has been sampled hands the second rule a
        // STALE level for the first: a TM1637 START is "DIO fell while CLK was
        // high", and decomposed that way a store that moves both lines either
        // synthesises a START that never happened or misses one that did.
        //
        // So: the whole snapshot is installed in the machine first, and only
        // then is anything raised. Inside any rule, `pin(X)` is the level pad X
        // holds AFTER the store, for every X.
        self.moved.clear();
        let mut changed_any = false;
        for i in 0..self.observed.len() {
            let level = self.sample_observed_level(pins, i);
            let was = self.last_seen[i].replace(level);
            self.preceding_hold[i] = None;
            if was.is_some() && was != Some(level) {
                self.preceding_hold[i] =
                    self.observed_since[i].map(|start| now.saturating_sub(start));
                self.observed_since[i] = Some(now);
            }
            // ⚠️ THE TWO PAD EVENTS DIFFER ON THE FIRST SAMPLE, AND THEY MUST.
            //
            // `on: { pin: X, edge: … }` is an EDGE event: it needs a previous
            // level, and the first pass has none, so it raises nothing. That is
            // the behaviour every part written against it depends on.
            //
            // `on: { pins: [...] }` is a LEVEL event — "these pads now hold
            // these levels" — and the first store is as much a statement of
            // levels as any later one. Skipping it would mean a combinational
            // part shows NOTHING until the second store: firmware that lights a
            // digit with one `BSRR` write and then leaves it alone would leave
            // the panel blank forever. It would also cost the TM1637 its first
            // START, because its idle-high seed IS a previous level, stated in
            // the descriptor rather than discovered from a pad.
            if self.listens_for_pin_sets && was != Some(level) {
                self.moved.push(self.observed[i].role.clone());
            }
            if was.is_none() {
                continue;
            }
            if was != Some(level) {
                changed_any = true;
            }
            self.last_changed[i] = was != Some(level);
        }

        // ── PHASE 2: the simultaneous-pad event, ONCE for the whole store ──
        //
        // Raised before the per-pad events so a part framed by two lines
        // decodes the store as one thing, and a part clocked on one line is
        // untouched.
        if self.listens_for_pin_sets && !self.moved.is_empty() {
            let names = std::mem::take(&mut self.moved);
            self.fire(Event::Pins {
                names: names.clone(),
            });
            self.drain_timer_requests();
            self.moved = names;
        }

        // ── PHASE 3: the per-pad edges, in observed order ──────────────────
        if changed_any {
            for i in 0..self.observed.len() {
                if !self.last_changed[i] {
                    continue;
                }
                self.last_changed[i] = false;
                let level = self.last_seen[i].unwrap_or(false);
                let event = Event::Pin {
                    name: self.observed[i].role.clone(),
                    edge: if level {
                        PinEdge::Rising
                    } else {
                        PinEdge::Falling
                    },
                };
                if let Some(held) = self.preceding_hold[i] {
                    let mut ctx = PinOnlyCtx {
                        slots: &mut self.slots,
                        expr_scale: &self.expr_scale,
                        expr_precision: &self.expr_precision,
                    };
                    self.machine
                        .fire_pin(&event, 0, held, self.cpu_hz, &mut ctx);
                } else {
                    self.fire(event);
                }
                // An edge rule may have started or stopped a timer.
                self.drain_timer_requests();
            }
        }

        self.advance_clock(now);
        if let Some(trace) = self.bus_trace.as_mut() {
            // Observe after Pins+edges and the clock tick so STOP / ACK /
            // GRID changes are stamped with the current device time.
            if changed_any {
                trace.observe(&self.machine, self.elapsed_us);
            }
        }
        self.drain_schedule_requests(now);

        self.drive_pending_outputs(pins);
        let interval = pins.peripheral_tick_interval();
        self.service_schedule_bank(pins, now, interval);
        self.sync_oscillators(pins, now);
        let composed: Vec<_> = self
            .pin_sampling
            .iter()
            .filter(|(_, sampling)| **sampling == labwired_config::PinSampling::OpenDrainRelease)
            .map(|(role, _)| {
                (
                    role.clone(),
                    self.sensor_levels.get(role).copied().unwrap_or(true),
                )
            })
            .collect();
        for (role, level) in composed {
            self.drive_output(pins, &role, level, true);
        }
    }

    fn flush_pending_input_drives(&mut self, pins: &mut dyn DevicePins) {
        if !self.powered || self.redrive_on_first_input.is_none() {
            return;
        }
        if self.can_service_on_input() {
            self.drive_pending_outputs(pins);
        }
        if !self.first_input_redrive_pending || self.last_driven.iter().all(Option::is_none) {
            return;
        }
        self.first_input_redrive_pending = false;
        // Reassert delivered levels without sampling pins or advancing the clock.
        for (pin, level) in self.driven.iter().zip(&self.last_driven) {
            if let Some(level) = *level {
                let strength = self.claim_strength(&pin.role, level);
                pin.drive(pins, &self.id, level, !self.passive, strength);
            }
        }
    }

    /// A deadline-serviced part waits for the tick after the stimulus: servicing
    /// it on input would anchor its queued timers one tick earlier than the walk.
    fn can_service_on_input(&self) -> bool {
        !self.deadline_serviced && !self.needs_per_cycle_service() && !self.has_grid_schedules()
    }

    fn next_edge_deadline_cycle(&self, now: u64, interval: u64) -> Option<u64> {
        if !self.powered {
            return None;
        }
        let g = interval.max(1);
        if self.deadline_serviced {
            // A tick walk would first act on the grid tick at or after it.
            return self
                .next_timer_service_cycle(now)?
                .div_ceil(g)
                .checked_mul(g);
        }
        let waves = self.oscillators.iter().filter_map(|o| {
            let at = o.next_toggle?.div_ceil(g).checked_mul(g)?;
            if at > now {
                return Some(at);
            }
            let next = at
                .checked_add(o.half_period_cycles?)?
                .div_ceil(g)
                .checked_mul(g)?;
            (next > now).then_some(next)
        });
        self.schedule_bank
            .next_deadline(interval)
            .into_iter()
            .chain(waves)
            .min()
    }

    fn service_scheduled_edges(&mut self, pins: &mut dyn DevicePins, now: u64, interval: u64) {
        if !self.powered {
            return;
        }
        if self.deadline_serviced {
            if self.anchoring() {
                self.input_stamp.get_or_insert(now);
            } else {
                self.input_stamp = None;
            }
            if self
                .next_edge_deadline_cycle(now, interval)
                .is_some_and(|due| due <= now)
            {
                self.service(pins, now);
                if !self.anchoring() {
                    self.input_stamp = None;
                }
            }
            return;
        }
        self.service_schedule_bank(pins, now, interval);
        for i in 0..self.oscillators.len() {
            let osc = &mut self.oscillators[i];
            let Some((half, edge)) = osc
                .half_period_cycles
                .zip(osc.next_toggle.filter(|&e| e <= now))
            else {
                continue;
            };
            let step = half.max(1);
            let count = (now - edge) / step + 1;
            if count % 2 == 1 {
                osc.level = !osc.level;
            }
            osc.next_toggle = count.checked_mul(step).and_then(|d| edge.checked_add(d));
            let (role, level) = (osc.output.clone(), osc.level);
            self.machine.set_scheduled_pin_level(&role, level);
            self.drive_output(pins, &role, level, true);
        }
    }
    fn schedule_revision(&self) -> u64 {
        self.schedule_bank
            .revision()
            .wrapping_add(self.oscillator_revision)
    }
    fn has_grid_schedules(&self) -> bool {
        !self.schedules.is_empty()
            && self
                .schedules
                .values()
                .all(|s| s.timing == labwired_config::ScheduleTiming::PeripheralTickGrid)
    }

    /// ⚠️ STATED, not inherited, and the two halves of the condition are each a
    /// fact a default would get wrong.
    ///
    /// A part that owns NO TIMER and is only pin/input-clocked (`grid_eligible`)
    /// can only change when firmware stores to an output register or the host
    /// writes a stimulus channel — *unless* it samples open-drain nets. The
    /// TM1637 and bare 7-segment digit are the pure edge/stimulus class:
    /// `edge_service_addrs` covers the store path and `set_input` flush covers
    /// stimulus. A tick pass would resample pads that cannot have moved. Left
    /// at the trait's `true`, a board carrying either would force
    /// `requires_cycle_accurate()` and pin `max_safe_tick_interval()` to 1.
    ///
    /// A membrane keypad is *not* that class: its rows/cols use
    /// `open_drain_release` sampling, so the net level can move without an MMIO
    /// edge the write hook sees. It must keep the per-cycle pass (trait default
    /// `true`), matching the oracle keypad and `keypad_migration_parity`.
    ///
    /// ⚠️ A `gpio_device` with `timers:` MUST NOT say false — its clock only
    /// advances on the tick. Exact-timing schedules (DHT) also stay true:
    /// `has_grid_schedules()` is false for them. The HX711 answers `true`
    /// through timers rather than an override somebody has to remember.
    // Grid-only finite schedules are serviced by resident deadlines when every
    // other action is synchronous with a host pad write. The bus separately
    // gates batching on its scheduler, timer, and live-cycle capabilities.
    fn needs_per_cycle_service(&self) -> bool {
        // A timer-only part is serviced at its deadlines
        // (`next_edge_deadline_cycle`), so it never pins the bus to the tick walk.
        if self.deadline_serviced {
            return false;
        }
        // Exact-timing schedules (DHT22 `timing: exact`) still need the tick —
        // their bitbang clock is not a PeripheralTickGrid resident deadline.
        // Empty schedules or all-grid schedules may opt out when the part is
        // otherwise pin/input-clocked *and* does not sample open-drain nets:
        // edge_service_addrs + set_input flush cover every change. Open-drain
        // matrix parts (keypad) stay on the tick.
        !self.timers.is_empty()
            || !(self.driven.is_empty()
                || self.grid_eligible
                    && !self.samples_open_drain()
                    && (self.schedules.is_empty() || self.has_grid_schedules()))
    }

    /// No timers and only pad/input rules (`grid_eligible`) means every change
    /// this part makes on its own is a schedule edge, and every pad edge is
    /// serviced from the write hook. So it is idle exactly when no schedule
    /// edge is pending: a DHT22 between reads, not during one.
    /// A running oscillator is never idle.
    fn idle_skip_safe(&self) -> bool {
        (!self.needs_per_cycle_service()
            || (self.grid_eligible && self.schedule_bank.next_deadline(1).is_none()))
            && self.oscillators.iter().all(|osc| osc.next_toggle.is_none())
    }

    fn edge_service_addrs(&self) -> &[u64] {
        &self.edge_addrs
    }

    /// A pins-only part has no controller trait to hang evidence on — it binds
    /// on PADS — so #1176 gave [`BusResidentDevice`] the seam directly. This is
    /// what fills it for a DESCRIPTOR: a part that declares an `artifact:`
    /// reports through the same door the hand-written models used, and a part
    /// that declares none answers `None` rather than an empty panel.
    fn evidence(&self) -> Option<&dyn crate::inspect::DeviceEvidence> {
        self.artifact.as_ref().map(|_| self as _)
    }

    fn as_sim_input(&mut self) -> &mut dyn SimInput {
        self
    }

    fn id(&self) -> &str {
        &self.id
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}

impl crate::inspect::DeviceEvidence for DeclarativeGpioDevice {
    fn artifacts(
        &self,
        id: &str,
        opts: &crate::inspect::InspectOpts,
    ) -> Vec<crate::inspect::Artifact> {
        let Some(artifact) = &self.artifact else {
            return Vec::new();
        };
        // The renderer needs a `RuleCtx` to evaluate a `meta.value:` expression
        // that reads `input()`. Building it here needs `&mut` slots, which an
        // evidence read does not have — so it reads a CLONE of the slots. That
        // is sound because rendering never writes: `set_input` on this context
        // would change a clone nobody keeps, and the only way to reach it is an
        // action, which a `meta.value:` expression cannot contain.
        let mut slots = self.slots.clone();
        let ctx = PinOnlyCtx {
            slots: &mut slots,
            expr_scale: &self.expr_scale,
            expr_precision: &self.expr_precision,
        };
        let mut rendered = artifact.render(&self.machine, &ctx, id, opts);
        if let Some(trace) = &self.bus_trace {
            // History rings are Acc/prove evidence. Always publish them (they
            // are small, CAP=64) so `include_bytes: false` inspect still sees
            // frames_seen / bus_frames / ack_count. `grids` mirrors the live
            // GRID RAM for callers that prefer raw bytes over decoded text.
            if let Some(meta) = rendered.meta.as_object_mut() {
                trace.write_meta(meta);
            }
        }
        // Published, never swallowed, and stamped with WHY it is blank.
        vec![if self.powered {
            rendered
        } else {
            super::supply::mark_unpowered(rendered)
        }]
    }
}

impl SimInput for DeclarativeGpioDevice {
    fn input_channels(&self) -> &[InputChannel] {
        self.exposed_channels.as_deref().unwrap_or(&self.channels)
    }

    fn set_input(&mut self, key: &str, value: f64) -> Result<(), SimInputError> {
        self.require_channel(key, value)?;
        self.slots.insert(key.to_string(), value);
        if !self.oscillators.is_empty() {
            for osc in &mut self.oscillators {
                osc.half_period_cycles = None;
            }
            self.oscillator_revision = self.oscillator_revision.wrapping_add(1);
        }
        self.fire(Event::Input {
            key: key.to_string(),
        });
        if self.first_input_redrive_pending && self.redrive_on_first_input.as_deref() == Some(key) {
            self.first_input_redrive_pending = false;
            self.redrive_outputs = true;
        }
        if self.input_timer_start_on_service {
            for (name, start, after_us) in self.machine.take_timer_requests() {
                self.pending_input_timers.insert(name, (start, after_us));
            }
        } else {
            self.drain_timer_requests();
        }
        Ok(())
    }

    fn component_id(&self) -> Option<&str> {
        Some(&self.id)
    }
}

/// Validate the static descriptor contract for the `gpio_device` primitive.
///
/// Kept separate from construction (like every sibling primitive) so manifest
/// preflight can reject an incomplete pack without resolving any pad.
pub(crate) fn validate_descriptor(desc: &DeviceDescriptor) -> Result<()> {
    if desc.behavior.primitive != "gpio_device" {
        anyhow::bail!(
            "declarative gpio kit requires behavior.primitive: gpio_device, got '{}'",
            desc.behavior.primitive
        );
    }
    let b = &desc.behavior;
    for role in &b.optional_outputs {
        anyhow::ensure!(
            b.outputs.contains(role) && !role.contains('['),
            "gpio_device '{}' optional_outputs names an undeclared or non-scalar output '{role}'",
            desc.r#type,
        );
    }
    for (var, key) in &b.config_bool_vars {
        anyhow::ensure!(
            b.vars.contains_key(var) && !key.trim().is_empty(),
            "gpio_device '{}' config_bool_vars must map a declared var to a config key: '{var}'",
            desc.r#type,
        );
    }
    if let Some(key) = &b.redrive_on_first_input {
        anyhow::ensure!(
            desc.metadata
                .as_ref()
                .is_some_and(|metadata| metadata.inputs.iter().any(|input| input.key == *key)),
            "gpio_device '{}' redrive_on_first_input names undeclared input '{key}'",
            desc.r#type,
        );
    }
    if b.pins.is_empty() && b.outputs.is_empty() {
        anyhow::bail!(
            "gpio_device '{}' binds no pins: a pins-only part with neither `pins:` nor \
             `outputs:` is wired to nothing",
            desc.r#type
        );
    }
    if b.rules.is_empty() && b.oscillators.is_empty() {
        anyhow::bail!(
            "gpio_device '{}' declares no `rules:` — its pins would never move",
            desc.r#type
        );
    }
    let mut seen = std::collections::BTreeSet::new();
    for (role, binding) in &b.pins {
        let valid = match binding {
            labwired_config::PinBinding::Scalar(key) => !key.trim().is_empty(),
            labwired_config::PinBinding::List(keys) => {
                (1..=labwired_config::MAX_PIN_GROUP_SIZE).contains(&keys.len())
                    && keys.iter().all(|key| !key.trim().is_empty())
            }
            labwired_config::PinBinding::ConfigList { config, count } => {
                !config.trim().is_empty()
                    && (1..=labwired_config::MAX_PIN_GROUP_SIZE).contains(count)
            }
        };
        anyhow::ensure!(
            valid,
            "gpio_device '{}' has an empty list or blank config key for pin role '{role}'",
            desc.r#type
        );
        for name in binding.names(role) {
            anyhow::ensure!(
                seen.insert(name.clone()),
                "gpio_device '{}' duplicates pin role '{name}'",
                desc.r#type
            );
        }
    }
    for role in b.pin_defaults.keys() {
        anyhow::ensure!(
            b.pins.contains_key(role) || seen.contains(role) || b.outputs.contains(role),
            "gpio_device '{}' pin_defaults names undeclared role '{role}'",
            desc.r#type
        );
    }
    let mut config_keys = std::collections::BTreeSet::new();
    for binding in b.pins.values() {
        match binding {
            labwired_config::PinBinding::Scalar(key) => {
                config_keys.insert(key.as_str());
            }
            labwired_config::PinBinding::List(keys) => {
                config_keys.extend(keys.iter().map(String::as_str));
            }
            // A list-valued placement needs a list, not one default pad label.
            labwired_config::PinBinding::ConfigList { .. } => {}
        }
    }
    for role in &b.outputs {
        config_keys.insert(b.output_pins.get(role).unwrap_or(role).as_str());
    }
    for (key, label) in &b.pin_config_defaults {
        anyhow::ensure!(
            !key.trim().is_empty() && config_keys.contains(key.as_str()) && !label.trim().is_empty(),
            "gpio_device '{}' pin_config_defaults has an undeclared/blank config key or blank pad label: '{key}'",
            desc.r#type
        );
    }
    for (name, spec) in &b.schedules {
        super::gpio_schedule::validate(spec).with_context(|| format!("schedule '{name}'"))?;
        anyhow::ensure!(
            b.outputs.contains(&spec.output),
            "schedule '{name}' names undeclared output"
        );
        let inputs: Vec<_> = desc
            .metadata
            .iter()
            .flat_map(|m| m.inputs.iter().map(|i| i.key.as_str()))
            .collect();
        for segment in &spec.segments {
            let holds: Vec<_> = match segment {
                labwired_config::ScheduleSegment::Hold { hold } => vec![hold],
                labwired_config::ScheduleSegment::Bits { bits } => {
                    let expr = labwired_config::expr::Expr::parse(&bits.value)?;
                    let mut names = Vec::new();
                    expr.input_names(&mut names);
                    for key in names {
                        anyhow::ensure!(
                            inputs.contains(&key.as_str()),
                            "schedule '{name}' references undeclared input '{key}'"
                        );
                    }
                    let mut names = Vec::new();
                    expr.var_names(&mut names);
                    for key in names {
                        anyhow::ensure!(
                            b.vars.contains_key(&key),
                            "schedule '{name}' references undeclared var '{key}'"
                        );
                    }
                    bits.zero.iter().chain(&bits.one).collect()
                }
            };
            for hold in holds {
                if let labwired_config::ScheduleDuration::InputLinear { input, .. } = &hold.us {
                    anyhow::ensure!(
                        inputs.contains(&input.as_str()),
                        "schedule '{name}' references undeclared input '{input}'"
                    );
                }
            }
        }
    }
    for (i, osc) in b.oscillators.iter().enumerate() {
        anyhow::ensure!(
            b.outputs.contains(&osc.output),
            "gpio_device '{}' oscillators[{i}] names undeclared output '{}'",
            desc.r#type,
            osc.output
        );
        for (f, s) in [
            ("enable", osc.enable.as_deref()),
            ("frequency_mhz", Some(osc.frequency_mhz.as_str())),
            ("frequency_divisor", osc.frequency_divisor.as_deref()),
        ] {
            if let Some(src) = s {
                parse_osc_expr(f, src)?;
            }
        }
    }
    for role in b.pin_sampling.keys() {
        anyhow::ensure!(
            seen.contains(role),
            "pin_sampling names undeclared observed pin '{role}'"
        );
    }
    // Compiling the expressions here is the whole point of preflight: a
    // malformed guard must be a load error naming the rule, not a surprise at
    // the first edge.
    labwired_config::compile_rules(&b.rules)
        .map_err(|e| anyhow!("{e}"))
        .with_context(|| format!("gpio_device '{}' has an invalid rule", desc.r#type))?;
    validate_rule_names(desc)?;
    // Same reason the rules are compiled here: a malformed artifact must be a
    // LOAD error naming the part, not a panel that renders nothing at the first
    // inspect.
    if let Some(artifact) = &b.artifact {
        artifact.validate(&desc.r#type)?;
    }
    Ok(())
}

/// Check every name a rule mentions against what the descriptor declares —
/// shared by the gpio, I²C and SPI primitives so a typo fails identically
/// whichever transport the part is on.
pub(crate) fn validate_rule_names(desc: &DeviceDescriptor) -> Result<()> {
    let b = &desc.behavior;
    let mut registers: Vec<String> = Vec::new();
    let mut fields: Vec<(String, String)> = Vec::new();
    for spec in b
        .i2c
        .iter()
        .flat_map(|s| s.registers.iter())
        .chain(b.spi.iter().flat_map(|s| s.registers.iter()))
    {
        registers.push(spec.name.clone());
        for bit in &spec.bits {
            fields.push((spec.name.clone(), bit.name.clone()));
        }
    }
    let vars: Vec<String> = b.vars.keys().cloned().collect();
    let fifos: Vec<String> = b.fifos.iter().map(|f| f.name.clone()).collect();
    let timers: Vec<String> = b.timers.iter().map(|t| t.name.clone()).collect();
    // Only the I2C engine emits conversion events. An unused i2c block on
    // another primitive must not make a dead subscription appear valid.
    let data_ready: Vec<String> = if b.primitive == "i2c_device" {
        b.i2c
            .iter()
            .flat_map(|spec| spec.data_ready.iter().map(|rule| rule.name.clone()))
            .collect()
    } else {
        Vec::new()
    };
    let pins: Vec<String> = b.pin_names();
    let inputs: Vec<String> = desc
        .metadata
        .as_ref()
        .map(|m| m.inputs.iter().map(|i| i.key.clone()).collect())
        .unwrap_or_default();
    let mut rules = b.rules.clone();
    for src in b
        .oscillators
        .iter()
        .flat_map(|o| {
            [
                o.enable.as_deref(),
                Some(o.frequency_mhz.as_str()),
                o.frequency_divisor.as_deref(),
            ]
        })
        .flatten()
        .chain(b.metrics.values().map(String::as_str))
    {
        rules.push(labwired_config::Rule {
            on: Event::Start,
            min_hold_us: None,
            when: Some(src.to_string()),
            actions: Vec::new(),
        });
    }
    for spec in b.schedules.values() {
        for segment in &spec.segments {
            if let labwired_config::ScheduleSegment::Bits { bits } = segment {
                rules.push(labwired_config::Rule {
                    on: Event::Start,
                    min_hold_us: None,
                    when: Some(bits.value.clone()),
                    actions: Vec::new(),
                });
            }
        }
    }
    labwired_config::validate_rule_names(
        &rules,
        &labwired_config::RuleNames {
            registers: &registers,
            fields: &fields,
            states: &b.states,
            vars: &vars,
            fifos: &fifos,
            timers: &timers,
            data_ready: &data_ready,
            outputs: &b.outputs,
            inputs: &inputs,
            pins: &pins,
            // Shared by the gpio, I²C and SPI primitives: a `frame_byte(N)` is
            // checked against the part's OWN `frames:` block, so a pins-only
            // part reading one is a load error and a framed part's index is
            // bounded by the declared length.
            frames: b.frames.as_ref(),
        },
    )
    .with_context(|| format!("part '{}' names something it does not declare", desc.r#type))
}

// ─── the kit wrapper ───────────────────────────────────────────────────────

/// A `gpio_device` descriptor as a [`PeripheralKit`], so a ported bit-banged
/// part keeps its entry in the peripheral MANIFEST.
///
/// Attach itself still goes through `SystemBus::attach_declarative_device` —
/// this adds no second attach path, it adds the metadata one. Without it a part
/// that becomes a `configs/devices/*.yaml` descriptor still attaches (the
/// universal resolver's declarative step finds it) but VANISHES from the
/// library: its label, its `config:` keys and its stimulus channels are gone
/// from the manifest the browser reads, and nothing fails. That is how `keypad`,
/// `dht22` and `rotary_encoder` came to be absent from it.
pub struct DeclarativeGpioKit {
    descriptor: DeviceDescriptor,
    channels: std::borrow::Cow<'static, [InputChannel]>,
    metadata: crate::peripherals::kit::KitMetadata,
}

impl std::fmt::Debug for DeclarativeGpioKit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DeclarativeGpioKit")
            .field("type", &self.descriptor.r#type)
            .finish()
    }
}

impl DeclarativeGpioKit {
    pub fn from_yaml(yaml: &str) -> Result<Self> {
        let descriptor = DeviceDescriptor::from_yaml(yaml)?;
        validate_descriptor(&descriptor)?;
        let channels = super::declarative_i2c::owned_channels(&descriptor);
        let metadata = super::declarative_i2c::owned_gpio_metadata(&descriptor, channels.clone());
        Ok(Self {
            descriptor,
            channels,
            metadata,
        })
    }
}

impl crate::peripherals::kit::PeripheralKit for DeclarativeGpioKit {
    fn metadata(&self) -> &crate::peripherals::kit::KitMetadata {
        &self.metadata
    }

    fn attach(&self, ctx: &mut crate::peripherals::kit::AttachCtx<'_>) -> Result<()> {
        // ONE attach path: the same call the universal resolver's declarative
        // step makes. A kit that built the device itself would be a second
        // implementation of pad binding, which is exactly the drift this
        // primitive exists to remove.
        let _ = self.channels;
        ctx.bus.attach_declarative_device(ctx.ext, &self.descriptor)
    }
}

/// Same bridge the I²C kits use: the registry is a `const` slice of
/// `&'static dyn PeripheralKit`, and a descriptor is parsed at runtime.
impl crate::peripherals::kit::PeripheralKit for std::sync::LazyLock<DeclarativeGpioKit> {
    fn metadata(&self) -> &crate::peripherals::kit::KitMetadata {
        std::sync::LazyLock::force(self).metadata()
    }
    fn attach(&self, ctx: &mut crate::peripherals::kit::AttachCtx<'_>) -> Result<()> {
        std::sync::LazyLock::force(self).attach(ctx)
    }
}

/// Avia HX711 24-bit load-cell ADC (declarative `hx711.yaml`).
///
/// Migrated from the hand-written `components/hx711.rs`, which is DELETED
/// along with its private `SystemBus::hx711` list and the `maybe_clock_hx711`
/// write hook — that hook is now the generic
/// [`BusResidentDevice::edge_service_addrs`] path any descriptor can use.
/// `tests/hx711_migration_parity.rs` pins the protocol.
pub static HX711_KIT: std::sync::LazyLock<DeclarativeGpioKit> = std::sync::LazyLock::new(|| {
    DeclarativeGpioKit::from_yaml(
        labwired_config::embedded_device_yaml("hx711").expect("hx711 descriptor is embedded"),
    )
    .expect("hx711.yaml is a valid declarative gpio descriptor")
});

// ---------------------------------------------------------------------------
// Framed-bus + panel-history recorder
//
// Absorbed from the former part-specific `components/tm1637_trace.rs` in V3
// Phase 2 Batch 8. What it knows is a protocol SHAPE, not a part: bytes shifted
// between START and STOP, each closed by a ninth (ACK) clock, and a panel whose
// RAM lives in named variables. Every variable it reads is a name the descriptor
// declares in `artifact.trace`, so a different panel bus with the same shape
// gets identical history by naming its own vars — nothing here mentions TM1637.
// ---------------------------------------------------------------------------
pub mod bus_frame_trace {
    use std::collections::VecDeque;

    use serde_json::{json, Value};

    use crate::peripherals::components::declarative_artifact::CompiledTrace;
    use crate::peripherals::components::rule_machine::RuleMachine;

    /// Cap on each history ring (oldest dropped). Enough for a multi-step Acc
    /// prove without ballooning the artifact.
    const CAP: usize = 64;

    /// Live framed-bus + panel history for one declarative peripheral, driven by
    /// the descriptor's `artifact.trace` block.
    #[derive(Debug)]
    pub struct PanelBusTrace {
        trace: CompiledTrace,
        /// How a RAM byte becomes a glyph, when the artifact declared a font.
        decode: Option<fn(u8) -> char>,
        last_in_txn: i64,
        last_expect_ack: i64,
        seeded: bool,
        txn_bytes: Vec<u8>,
        current_grids: Vec<u8>,
        last_grids: Vec<u8>,
        last_display_on: i64,
        last_bright: i64,
        frames_seen: VecDeque<Value>,
        bus_frames: VecDeque<Value>,
        ack_count: u64,
        framing_errors: u64,
    }

    impl PanelBusTrace {
        /// Attach a recorder to a compiled `artifact.trace`, with the artifact's
        /// font decoder so panel frames carry the same `text` the renderer shows.
        pub fn new(trace: CompiledTrace, decode: Option<fn(u8) -> char>) -> Self {
            let grids = trace.grids().len();
            Self {
                trace,
                decode,
                last_in_txn: 0,
                last_expect_ack: 0,
                seeded: false,
                txn_bytes: Vec::new(),
                current_grids: vec![0; grids],
                last_grids: vec![0; grids],
                last_display_on: 0,
                last_bright: 0,
                frames_seen: VecDeque::new(),
                bus_frames: VecDeque::new(),
                ack_count: 0,
                framing_errors: 0,
            }
        }

        /// Observe post-rule state after a Pins (or equivalent) event.
        pub fn observe(&mut self, machine: &RuleMachine, t_us: u64) {
            let in_txn = machine.var(self.trace.in_txn());
            let expect_ack = machine.var(self.trace.expect_ack());
            let byte = machine.var(self.trace.byte()) as u8;
            let grids: Vec<u8> = self
                .trace
                .grids()
                .iter()
                .map(|name| machine.var(name) as u8)
                .collect();
            let display_on = self
                .trace
                .display_on()
                .map(|name| machine.var(name))
                .unwrap_or(0);
            let bright = self
                .trace
                .brightness()
                .map(|name| machine.var(name))
                .unwrap_or(0);
            self.current_grids.clone_from(&grids);

            if !self.seeded {
                self.last_in_txn = in_txn;
                self.last_expect_ack = expect_ack;
                self.last_grids.clone_from(&grids);
                self.last_display_on = display_on;
                self.last_bright = bright;
                self.seeded = true;
                return;
            }

            if self.last_in_txn == 0 && in_txn == 1 {
                // Fresh START. A prior STOP may leave a partial bit count from the
                // CLK↑/DIO↓ prelude (the sample rule fires before STOP); that is
                // normal, not a framing error. Only a pending ACK is corrupt.
                if self.last_expect_ack != 0 {
                    self.framing_errors = self.framing_errors.saturating_add(1);
                }
                self.txn_bytes.clear();
            }

            // Byte completed: the close-byte rule raises expect_ack 0→1 with the
            // shifted byte latched.
            if self.last_expect_ack == 0 && expect_ack == 1 {
                self.txn_bytes.push(byte);
            }

            // ACK clock consumed: expect_ack 1→0 while still in the transaction.
            if self.last_expect_ack == 1 && expect_ack == 0 && in_txn == 1 {
                self.ack_count = self.ack_count.saturating_add(1);
            }

            // STOP: publish the transaction. A pending ACK (byte closed, ninth
            // clock never seen) is a framing error. A non-zero bit count is the
            // normal STOP prelude and is not.
            //
            // Panel frames are recorded here (not mid-byte) so each completed RAM
            // write — including an identical re-paint — gets one timestamp.
            // Countdown timing needs that re-paint of the start value.
            if self.last_in_txn == 1 && in_txn == 0 {
                if self.last_expect_ack == 1 {
                    self.framing_errors = self.framing_errors.saturating_add(1);
                }
                if !self.txn_bytes.is_empty() {
                    let bytes = std::mem::take(&mut self.txn_bytes);
                    let is_data_write = self.is_ram_write(&bytes);
                    self.push_bus(t_us, bytes);
                    // One frame per RAM write (incl. identical re-paint). A control
                    // write alone only records when on/brightness actually change —
                    // avoids doubling every repaint into CAP.
                    if is_data_write
                        || grids != self.last_grids
                        || display_on != self.last_display_on
                        || bright != self.last_bright
                    {
                        let mut frame = json!({
                            "t_us": t_us,
                            "grids": grids,
                            "display_on": display_on != 0,
                            "brightness": bright,
                        });
                        if let Some(decode) = self.decode {
                            let text: String = grids.iter().map(|b| decode(*b)).collect();
                            frame["text"] = Value::String(text);
                        }
                        self.push_frame(frame);
                        self.last_grids.clone_from(&grids);
                        self.last_display_on = display_on;
                        self.last_bright = bright;
                    }
                }
            }

            self.last_in_txn = in_txn;
            self.last_expect_ack = expect_ack;
        }

        /// A transaction counts as a panel-RAM write when its first byte falls in
        /// the declared command range and it carries at least one byte per grid.
        fn is_ram_write(&self, bytes: &[u8]) -> bool {
            match self.trace.data_write() {
                Some((lo, hi)) => {
                    bytes.len() > self.trace.grids().len()
                        && bytes.first().is_some_and(|b| (lo..=hi).contains(b))
                }
                None => false,
            }
        }

        fn push_bus(&mut self, t_us: u64, bytes: Vec<u8>) {
            if self.bus_frames.len() >= CAP {
                self.bus_frames.pop_front();
            }
            self.bus_frames
                .push_back(json!({ "t_us": t_us, "bytes": bytes }));
        }

        fn push_frame(&mut self, frame: Value) {
            if self.frames_seen.len() >= CAP {
                self.frames_seen.pop_front();
            }
            self.frames_seen.push_back(frame);
        }

        /// Merge history into an artifact meta map (caller owns include_bytes gate).
        pub fn write_meta(&self, meta: &mut serde_json::Map<String, Value>) {
            meta.insert("grids".into(), json!(self.current_grids));
            meta.insert(
                "frames_seen".into(),
                Value::Array(self.frames_seen.iter().cloned().collect()),
            );
            meta.insert(
                "bus_frames".into(),
                Value::Array(self.bus_frames.iter().cloned().collect()),
            );
            meta.insert("ack_count".into(), json!(self.ack_count));
            meta.insert("framing_errors".into(), json!(self.framing_errors));
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE: &str = r#"
type: test_gpio_device
behavior:
  primitive: gpio_device
  pins: { CLK: clk_pin }
  outputs: [OUT]
  vars: { n: 0 }
  timers:
    - { name: tick, period_us: 100, start: on_reset }
  rules:
    - on: { pin: CLK, edge: rising }
      do: [ { var: n, value: "var(n) + 1" }, { pin: OUT, level: 1 } ]
    - on: { pin: CLK, edge: falling }
      do: [ { pin: OUT, level: 0 } ]
    - on: { timer: tick }
      do: [ { var: n, value: "var(n) + 100" } ]
metadata:
  inputs:
    - { key: weight, label: W, unit: g, min: 0, max: 10, default: 1 }
"#;

    #[test]
    fn non_i2c_primitives_reject_data_ready_even_with_an_unused_i2c_block() {
        let i2c: labwired_config::I2cSpec = serde_yaml::from_str(
            r#"
default_address: 0x29
registers:
  - { name: START, addr: 0, width: 1, endian: be, access: rw, reset: 0 }
  - { name: READY, addr: 1, width: 1, endian: be, access: r, reset: 0 }
data_ready:
  - name: sample
    start_register: START
    start_mask: 1
    ready_register: READY
    ready_mask: 1
    conversion_us: 10
"#,
        )
        .unwrap();
        let subscription: labwired_config::Rule =
            serde_yaml::from_str("{ on: { data_ready: sample }, do: [] }").unwrap();

        for fixture in [FIXTURE, include_str!("declarative_spi_fixture.yaml")] {
            for with_i2c_block in [false, true] {
                let mut desc = DeviceDescriptor::from_yaml(fixture).unwrap();
                if with_i2c_block {
                    desc.behavior.i2c = Some(i2c.clone());
                }
                let validate = |desc: &DeviceDescriptor| match desc.behavior.primitive.as_str() {
                    "gpio_device" => validate_descriptor(desc),
                    "spi_device" => super::super::declarative_spi::validate_descriptor(desc),
                    _ => unreachable!("test uses only GPIO and SPI fixtures"),
                };
                validate(&desc).expect("legacy descriptor without a subscription remains valid");
                desc.behavior.rules.push(subscription.clone());
                let error = format!(
                    "{:#}",
                    validate(&desc).expect_err("non-I2C conversion subscription must fail")
                );
                assert!(
                    error.contains("on.data_ready")
                        && error.contains("no data-ready conversion named 'sample'"),
                    "{}, with_i2c_block {with_i2c_block}: {error}",
                    desc.behavior.primitive
                );
            }
        }
    }

    /// A [`DevicePins`] over a flat word map, so a test can drive an "MCU
    /// output" and read back what the device drove without a whole bus.
    #[derive(Default)]
    struct FakePads {
        words: BTreeMap<u64, u32>,
    }

    impl DevicePins for FakePads {
        fn output_bit(&self, addr: u64, bit: u8) -> Option<bool> {
            self.words.get(&addr).map(|v| (v >> bit) & 1 != 0)
        }
        fn drive_idr_bit(&mut self, addr: u64, bit: u8, high: bool) {
            let v = self.words.entry(addr).or_insert(0);
            if high {
                *v |= 1 << bit;
            } else {
                *v &= !(1 << bit);
            }
        }
        fn drive_input_bit(&mut self, _addr: u64, _bit: u8, _high: bool) -> bool {
            false
        }
    }

    fn device() -> (DeclarativeGpioDevice, FakePads) {
        let desc = DeviceDescriptor::from_yaml(FIXTURE).expect("fixture parses");
        validate_descriptor(&desc).expect("fixture validates");
        const CH: &[InputChannel] = &[InputChannel {
            key: std::borrow::Cow::Borrowed("weight"),
            label: std::borrow::Cow::Borrowed("W"),
            unit: std::borrow::Cow::Borrowed("g"),
            min: 0.0,
            max: 10.0,
            default: None,
        }];
        let dev = DeclarativeGpioDevice::new(
            "scale".into(),
            &desc,
            vec![BoundPin {
                role: "CLK".into(),
                addr: 0x1000,
                bit: 3,
            }],
            vec![BoundPin {
                role: "OUT".into(),
                addr: 0x2000,
                bit: 5,
            }],
            8_000_000,
            CH.into(),
        )
        .expect("constructs");
        (dev, FakePads::default())
    }

    #[test]
    fn exposure_error_names_the_placement_and_its_model() {
        let (dev, _) = device();
        let error = format!(
            "{:#}",
            dev.with_exposed_inputs(&["nope"])
                .expect_err("an undeclared input must be rejected")
        );
        assert!(error.contains("gpio_device 'scale'"), "{error}");
        assert!(error.contains("model 'test_gpio_device'"), "{error}");
        assert!(
            !error.contains("gpio_device 'test_gpio_device'"),
            "the placement id slot must not be filled with the model type: {error}"
        );
    }

    fn sensor(kind: &str, hz: u64) -> (DeclarativeGpioDevice, FakePads) {
        let desc = DeviceDescriptor::embedded(kind).unwrap().unwrap();
        validate_descriptor(&desc).unwrap();
        let data = kind.starts_with("dht");
        let dev = DeclarativeGpioDevice::new(
            kind.into(),
            &desc,
            vec![BoundPin {
                role: if data { "DATA" } else { "TRIG" }.into(),
                addr: 1,
                bit: 0,
            }],
            vec![BoundPin {
                role: if data { "DATA" } else { "ECHO" }.into(),
                addr: 2,
                bit: 0,
            }],
            hz,
            super::super::declarative_i2c::owned_channels(&desc),
        )
        .unwrap();
        (dev, FakePads::default())
    }

    /// Every (kind, °C, %RH, cpu_hz) the DHT golden table pins.
    fn dht_cases() -> Vec<(&'static str, f64, f64, u64)> {
        let mut cases = Vec::new();
        for kind in ["dht22", "dht11"] {
            for (t, h) in [
                (22.0, 50.0),
                (-0.01, 65.3),
                (-0.0, 65.3),
                (-1e-50, 65.3),
                (-12.35, 89.95),
                (79.95, 99.95),
                (-100.0, 120.0),
                (100.0, -20.0),
            ] {
                for hz in [1_000_000, 1_500_001, 32_768] {
                    cases.push((kind, t, h, hz));
                }
            }
        }
        cases
    }

    /// Cycle of the host's release after the 1 ms start pulse, and the end of
    /// the observed window (6 ms later), at `hz`.
    fn dht_window(hz: u64) -> (u64, u64) {
        let release = 10 + (1000.0 * (hz as f64 / 1e6)) as u64;
        (release, release + (6000.0 * (hz as f64 / 1e6)) as u64)
    }

    /// FNV-1a 64 over `(cycle - release, level)` edges of the pad waveform.
    fn dht_edge_digest(edges: &[(u64, bool)]) -> u64 {
        edges
            .iter()
            .flat_map(|(at, level)| at.to_le_bytes().into_iter().chain([*level as u8]))
            .fold(0xcbf2_9ce4_8422_2325, |h, b| {
                (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
            })
    }

    /// Collapse a per-cycle level trace into its edges (first sample included).
    fn dht_edges(window: (u64, u64), mut level_at: impl FnMut(u64) -> bool) -> Vec<(u64, bool)> {
        let mut edges: Vec<(u64, bool)> = Vec::new();
        for now in window.0..window.1 {
            let level = level_at(now);
            if edges.last().map(|e| e.1) != Some(level) {
                edges.push((now - window.0, level));
            }
        }
        edges
    }

    /// Goldens captured from the deleted hand-written DHT22/DHT11 timing
    /// oracle, one row per [`dht_cases`] entry, in order:
    /// `(kind, °C, %RH, cpu_hz, armed 40-bit frame, pad edge count, edge digest)`.
    #[rustfmt::skip]
    const DHT_GOLDENS: &[(&str, f64, f64, u64, u64, usize, u64)] = &[
        ("dht22", 22.0, 50.0, 1000000, 0x01f400dcd1, 85, 0x0bebe249bd76c25b),
        ("dht22", 22.0, 50.0, 1500001, 0x01f400dcd1, 85, 0x8fbca8dd1185857c),
        ("dht22", 22.0, 50.0, 32768, 0x01f400dcd1, 34, 0x429f0041c2040495),
        ("dht22", -0.01, 65.3, 1000000, 0x028d80000f, 85, 0x122401c15e472487),
        ("dht22", -0.01, 65.3, 1500001, 0x028d80000f, 85, 0x2305d9b6247d42dd),
        ("dht22", -0.01, 65.3, 32768, 0x028d80000f, 24, 0xc3e8635444559c40),
        ("dht22", -0.0, 65.3, 1000000, 0x028d00008f, 85, 0x06a118acab498f55),
        ("dht22", -0.0, 65.3, 1500001, 0x028d00008f, 85, 0xbd41425d3bddf1a5),
        ("dht22", -0.0, 65.3, 32768, 0x028d00008f, 24, 0xa2d106a25af01bc0),
        ("dht22", -1e-50, 65.3, 1000000, 0x028d00008f, 85, 0x06a118acab498f55),
        ("dht22", -1e-50, 65.3, 1500001, 0x028d00008f, 85, 0xbd41425d3bddf1a5),
        ("dht22", -1e-50, 65.3, 32768, 0x028d00008f, 24, 0xa2d106a25af01bc0),
        ("dht22", -12.35, 89.95, 1000000, 0x0384807c83, 85, 0xdcf93ac398b8a19f),
        ("dht22", -12.35, 89.95, 1500001, 0x0384807c83, 85, 0x69497a0f950eeb1d),
        ("dht22", -12.35, 89.95, 32768, 0x0384807c83, 30, 0x80cdb12716d9c499),
        ("dht22", 79.95, 99.95, 1000000, 0x03e803200e, 85, 0xec80b4010fcee57b),
        ("dht22", 79.95, 99.95, 1500001, 0x03e803200e, 85, 0xd050c30f8eae5d9a),
        ("dht22", 79.95, 99.95, 32768, 0x03e803200e, 28, 0xbe4f144150103d78),
        ("dht22", -100.0, 120.0, 1000000, 0x03e88190fc, 85, 0xdcabb924426e5880),
        ("dht22", -100.0, 120.0, 1500001, 0x03e88190fc, 85, 0x375fe2ab7d409c9d),
        ("dht22", -100.0, 120.0, 32768, 0x03e88190fc, 36, 0x183d88521e960a56),
        ("dht22", 100.0, -20.0, 1000000, 0x0000032023, 85, 0x4c6dabb92b90ccea),
        ("dht22", 100.0, -20.0, 1500001, 0x0000032023, 85, 0xfdf724b05102fae0),
        ("dht22", 100.0, -20.0, 32768, 0x0000032023, 16, 0x7f7fc173fd50826c),
        ("dht11", 22.0, 50.0, 1000000, 0x3200160048, 85, 0x2679888bf3f6aa16),
        ("dht11", 22.0, 50.0, 1500001, 0x3200160048, 85, 0x7f9f106581ec3b69),
        ("dht11", 22.0, 50.0, 32768, 0x3200160048, 20, 0xcc95118dcd080468),
        ("dht11", -0.01, 65.3, 1000000, 0x4100000041, 85, 0x678008582fa04f54),
        ("dht11", -0.01, 65.3, 1500001, 0x4100000041, 85, 0x97504fc9c4158f38),
        ("dht11", -0.01, 65.3, 32768, 0x4100000041, 12, 0xcbe4c85e119ceb8c),
        ("dht11", -0.0, 65.3, 1000000, 0x4100000041, 85, 0x678008582fa04f54),
        ("dht11", -0.0, 65.3, 1500001, 0x4100000041, 85, 0x97504fc9c4158f38),
        ("dht11", -0.0, 65.3, 32768, 0x4100000041, 12, 0xcbe4c85e119ceb8c),
        ("dht11", -1e-50, 65.3, 1000000, 0x4100000041, 85, 0x678008582fa04f54),
        ("dht11", -1e-50, 65.3, 1500001, 0x4100000041, 85, 0x97504fc9c4158f38),
        ("dht11", -1e-50, 65.3, 32768, 0x4100000041, 12, 0xcbe4c85e119ceb8c),
        ("dht11", -12.35, 89.95, 1000000, 0x5a0000005a, 85, 0x4fae18349be51432),
        ("dht11", -12.35, 89.95, 1500001, 0x5a0000005a, 85, 0x1492a85993374c60),
        ("dht11", -12.35, 89.95, 32768, 0x5a0000005a, 20, 0x95764c457383dcf4),
        ("dht11", 79.95, 99.95, 1000000, 0x6400320096, 85, 0x2ddf4577939b1178),
        ("dht11", 79.95, 99.95, 1500001, 0x6400320096, 85, 0xf7901fae5715014f),
        ("dht11", 79.95, 99.95, 32768, 0x6400320096, 24, 0x9eb0076f27f3ee2e),
        ("dht11", -100.0, 120.0, 1000000, 0x6400000064, 85, 0x99bcc89864e111a7),
        ("dht11", -100.0, 120.0, 1500001, 0x6400000064, 85, 0xafc65bad2a04cd86),
        ("dht11", -100.0, 120.0, 32768, 0x6400000064, 16, 0xae7225d70aa6c4b0),
        ("dht11", 100.0, -20.0, 1000000, 0x0000320032, 85, 0xb36a7756ed3bff1d),
        ("dht11", 100.0, -20.0, 1500001, 0x0000320032, 85, 0xe75feac146fe6645),
        ("dht11", 100.0, -20.0, 32768, 0x0000320032, 16, 0x49b3657ad91727a4),
    ];

    #[test]
    fn declarative_dht_matches_oracle_golden_for_every_cycle_and_latches_inputs() {
        let cases = dht_cases();
        assert_eq!(cases.len(), DHT_GOLDENS.len());
        for (&(kind, t, h, hz), &(g_kind, g_t, g_h, g_hz, frame, edge_count, digest)) in
            cases.iter().zip(DHT_GOLDENS)
        {
            assert_eq!(
                (kind, t.to_bits(), h.to_bits(), hz),
                (g_kind, g_t.to_bits(), g_h.to_bits(), g_hz),
                "golden table order"
            );
            let (mut dev, mut pads) = sensor(kind, hz);
            dev.seed_input("temperature", t);
            dev.seed_input("humidity", h);
            let window = dht_window(hz);
            pads.drive_idr_bit(1, 0, false);
            dev.service(&mut pads, 10);
            pads.drive_idr_bit(1, 0, true);
            dev.service(&mut pads, window.0);
            assert_eq!(
                dev.machine.var("frame") as u64,
                frame,
                "{kind} {t} {h} {hz}"
            );
            // A stimulus change mid-frame must not reach the latched frame.
            dev.set_input("temperature", 42.0).unwrap();
            let edges = dht_edges(window, |now| {
                dev.service_scheduled_edges(&mut pads, now, 1);
                pads.output_bit(2, 0).expect("the DATA pad is driven")
            });
            assert_eq!(
                (edges.len(), dht_edge_digest(&edges)),
                (edge_count, digest),
                "{kind} {t} {h} {hz}: pad waveform diverged from the oracle golden"
            );
        }
    }

    #[test]
    fn dht_is_idle_skip_safe_only_between_frames() {
        let (mut dev, mut pads) = sensor("dht22", 1_000_000);
        assert!(
            dev.needs_per_cycle_service(),
            "still one instruction per batch"
        );
        assert!(dev.idle_skip_safe(), "idle before a read");
        pads.drive_idr_bit(1, 0, false);
        dev.service(&mut pads, 10);
        assert!(dev.idle_skip_safe(), "the start pulse is a host edge");
        pads.drive_idr_bit(1, 0, true);
        dev.service(&mut pads, 1010);
        assert!(!dev.idle_skip_safe(), "a frame is in flight");
        let mut now = 1010;
        while let Some(at) = dev.next_edge_deadline_cycle(now, 1) {
            now = at;
            dev.service_scheduled_edges(&mut pads, now, 1);
        }
        assert!(now > 4000, "the whole frame ran: {now}");
        assert!(dev.idle_skip_safe(), "idle again after the frame");
    }

    #[test]
    fn invalid_dynamic_emission_reports_fault_and_keeps_old_generation() {
        let (mut dev, mut pads) = sensor("hc-sr04", 1_000_000);
        pads.drive_idr_bit(1, 0, true);
        dev.service(&mut pads, 10);
        let revision = dev.schedule_revision();
        let deadline = dev.next_edge_deadline_cycle(10, 1);
        pads.drive_idr_bit(1, 0, false);
        dev.service(&mut pads, 11);
        // A rule can set an engineering slot outside the external stimulus API.
        dev.slots.insert("distance".into(), -1.0);
        pads.drive_idr_bit(1, 0, true);
        dev.service(&mut pads, 12);
        assert!(dev.schedule_fault().unwrap().contains("nonnegative"));
        assert_eq!(dev.schedule_revision(), revision);
        assert_eq!(dev.next_edge_deadline_cycle(12, 1), deadline);
    }

    #[test]
    fn dht_requires_observed_low_duration_and_falling_aborts() {
        let (mut dev, mut pads) = sensor("dht22", 1_000_000);
        pads.drive_idr_bit(1, 0, true);
        dev.service(&mut pads, 5000);
        assert_eq!(dev.next_edge_deadline_cycle(5000, 1), None);
        pads.drive_idr_bit(1, 0, false);
        dev.service(&mut pads, 6000);
        pads.drive_idr_bit(1, 0, true);
        dev.service(&mut pads, 6999);
        assert_eq!(dev.next_edge_deadline_cycle(6999, 1), None);
        pads.drive_idr_bit(1, 0, false);
        dev.service(&mut pads, 7000);
        pads.drive_idr_bit(1, 0, true);
        dev.service(&mut pads, 8000);
        assert_eq!(dev.next_edge_deadline_cycle(8000, 1), Some(8030));
        dev.service_scheduled_edges(&mut pads, 8030, 1);
        assert_eq!(pads.output_bit(2, 0), Some(false));
        pads.drive_idr_bit(1, 0, false);
        dev.service(&mut pads, 8040);
        assert_eq!(dev.next_edge_deadline_cycle(8040, 1), None);
        assert_eq!(
            pads.output_bit(2, 0),
            Some(false),
            "host low wins over cancelled sensor idle"
        );
    }
    #[test]
    fn hcsr04_retrigger_replaces_active_window_with_new_latched_distance() {
        let (mut dev, mut pads) = sensor("hc-sr04", 1_000_000);
        let mut oracle =
            crate::peripherals::hc_sr04::HcSr04::new("oracle".into(), 1, 0, 2, 0, 1_000_000, 50.0);
        pads.drive_idr_bit(1, 0, true);
        dev.service(&mut pads, 0);
        oracle.observe_trig(true, 0);
        dev.service_scheduled_edges(&mut pads, 250, 1);
        assert_eq!(pads.output_bit(2, 0), Some(true));
        dev.set_input("distance", 2.25).unwrap();
        oracle.set_distance_cm(2.25);
        pads.drive_idr_bit(1, 0, false);
        dev.service(&mut pads, 260);
        oracle.observe_trig(false, 260);
        pads.drive_idr_bit(1, 0, true);
        dev.service(&mut pads, 261);
        oracle.observe_trig(true, 261);
        dev.set_input("distance", 400.0).unwrap();
        for now in 261..700 {
            dev.service_scheduled_edges(&mut pads, now, 1);
            assert_eq!(
                pads.output_bit(2, 0),
                Some(oracle.echo_high_at(now)),
                "{now}"
            );
        }
    }

    #[test]
    fn hcsr04_fractional_width_matches_oracle_and_retrigger_latches() {
        for hz in [1_000_000, 1_500_001, 1000] {
            for distance in [2.1, 50.125, 399.9, -10.0, 400.0] {
                let (mut dev, mut pads) = sensor("hc-sr04", hz);
                dev.seed_input("distance", distance);
                let mut oracle = crate::peripherals::hc_sr04::HcSr04::new(
                    "oracle".into(),
                    1,
                    0,
                    2,
                    0,
                    hz,
                    distance as f32,
                );
                pads.drive_idr_bit(1, 0, true);
                dev.service(&mut pads, 7);
                oracle.observe_trig(true, 7);
                dev.set_input("distance", 250.0).unwrap();
                for now in 7..7 + (24000.0 * (hz as f64 / 1e6)) as u64 {
                    dev.service_scheduled_edges(&mut pads, now, 1);
                    assert_eq!(
                        pads.output_bit(2, 0),
                        Some(oracle.echo_high_at(now)),
                        "{hz} {distance} {now}"
                    );
                }
            }
        }
    }

    #[test]
    fn scheduled_reply_is_latched_and_serviced_without_sampling_host() {
        let yaml = FIXTURE.replace("  vars: { n: 0 }", "  vars: { n: 0 }\n  schedules:\n    reply:\n      output: OUT\n      idle: false\n      final: false\n      timing: exact\n      segments: [{hold: {level: false, us: 30}}, {hold: {level: true, us: 80}}]")
            .replace("{ var: n, value: \"var(n) + 1\" }, { pin: OUT, level: 1 }", "{ emit_schedule: reply }");
        let desc = DeviceDescriptor::from_yaml(&yaml).unwrap();
        let (old, mut pads) = device();
        let mut dev = DeclarativeGpioDevice::new(
            "schedule".into(),
            &desc,
            old.observed,
            old.driven,
            1_000_000,
            old.channels,
        )
        .unwrap();
        dev.service(&mut pads, 0);
        pads.drive_idr_bit(0x1000, 3, true);
        dev.service(&mut pads, 10);
        assert_eq!(dev.next_edge_deadline_cycle(10, 1), Some(40));
        dev.service_scheduled_edges(&mut pads, 39, 1);
        assert_eq!(pads.output_bit(0x2000, 5), Some(false));
        dev.service_scheduled_edges(&mut pads, 40, 1);
        assert_eq!(pads.output_bit(0x2000, 5), Some(true));
        dev.service_scheduled_edges(&mut pads, 120, 1);
        assert_eq!(pads.output_bit(0x2000, 5), Some(false));
    }

    #[test]
    fn placement_seed_clamping_is_opt_in_for_existing_gpio_descriptors() {
        let (mut dev, _) = device();
        dev.seed_input("weight", 11.0);
        assert_eq!(dev.input_value("weight"), Some(11.0));
        let (mut dht, _) = sensor("dht22", 1_000_000);
        dht.seed_input("temperature", 100.0);
        assert_eq!(dht.input_value("temperature"), Some(80.0));
    }

    #[test]
    fn an_mcu_edge_reaches_a_rule_and_the_answer_reaches_a_pad() {
        let (mut dev, mut pads) = device();
        // Anchor: the first pass only samples.
        dev.service(&mut pads, 0);
        assert_eq!(pads.output_bit(0x2000, 5), None, "nothing driven yet");

        pads.drive_idr_bit(0x1000, 3, true); // the MCU raises CLK
        dev.service(&mut pads, 1);
        assert_eq!(dev.rule_machine().var("n"), 1);
        assert_eq!(pads.output_bit(0x2000, 5), Some(true), "OUT followed CLK");

        pads.drive_idr_bit(0x1000, 3, false);
        dev.service(&mut pads, 2);
        assert_eq!(pads.output_bit(0x2000, 5), Some(false));
        assert_eq!(
            dev.rule_machine().var("n"),
            1,
            "a falling edge is not a rise"
        );
    }

    #[test]
    fn the_derived_clock_fires_timers_from_cycles() {
        let (mut dev, mut pads) = device();
        dev.service(&mut pads, 0);
        // 8 MHz ⇒ 8 cycles per µs; a 100 µs period is 800 cycles.
        dev.service(&mut pads, 799);
        assert_eq!(dev.rule_machine().var("n"), 0, "inside the first period");
        dev.service(&mut pads, 800);
        assert_eq!(dev.rule_machine().var("n"), 100, "the timer came due");
    }

    #[test]
    fn a_sub_microsecond_tick_does_not_lose_time() {
        let (mut dev, mut pads) = device();
        dev.service(&mut pads, 0);
        // One cycle at a time: 8 cycles = 1 µs. Without the remainder each
        // call would convert to 0 µs and the clock would never move at all.
        for c in 1..=800 {
            dev.service(&mut pads, c);
        }
        assert_eq!(dev.rule_machine().var("n"), 100);
    }

    #[test]
    fn microsecond_timers_keep_fractional_cpu_clock_remainders() {
        for hz in [32_768, 499_999, 1_500_001, 8_000_000] {
            let (mut dev, mut pads) = device();
            dev.cpu_hz = hz;
            dev.service(&mut pads, 0);
            for cycle in 1..=10_000 {
                dev.service(&mut pads, cycle);
                let expected = (cycle * 1_000_000 / hz / 100) * 100;
                assert_eq!(
                    dev.rule_machine().var("n"),
                    expected as i64,
                    "hz={hz}, cycle={cycle}"
                );
            }
        }
    }

    #[test]
    fn pin_config_defaults_reject_undeclared_keys_and_blank_labels() {
        for defaults in ["{ typo: PA0 }", "{ clk_pin: '' }", "{ '': PA0 }"] {
            let yaml = FIXTURE.replace(
                "  outputs: [OUT]",
                &format!("  outputs: [OUT]\n  pin_config_defaults: {defaults}"),
            );
            let desc = DeviceDescriptor::from_yaml(&yaml).unwrap();
            let err = validate_descriptor(&desc).unwrap_err();
            assert!(err.to_string().contains("pin_config_defaults"), "{err}");
        }
    }

    #[test]
    fn gpio_timing_policies_have_backward_compatible_serialized_defaults() {
        let desc = DeviceDescriptor::from_yaml(FIXTURE).unwrap();
        assert_eq!(
            desc.behavior.timer_clock,
            labwired_config::GpioTimerClock::Microseconds
        );
        assert!(!desc.behavior.input_timer_start_on_service);
        assert!(desc.behavior.pin_config_defaults.is_empty());
        let yaml = serde_yaml::to_string(&desc).unwrap();
        let restored = DeviceDescriptor::from_yaml(&yaml).unwrap();
        assert_eq!(restored.behavior.timer_clock, desc.behavior.timer_clock);
        let rotary = DeviceDescriptor::embedded("rotary_encoder")
            .unwrap()
            .unwrap();
        let yaml = serde_yaml::to_string(&rotary).unwrap();
        let restored = DeviceDescriptor::from_yaml(&yaml).unwrap();
        assert_eq!(
            restored.behavior.timer_clock,
            labwired_config::GpioTimerClock::CyclesFloor
        );
        assert!(restored.behavior.input_timer_start_on_service);
        assert_eq!(restored.behavior.pin_config_defaults["clk_pin"], "PA0");
        for invalid in [
            "  timer_clock: cpu_ticks\n",
            "  input_timer_start_on_service: later\n",
        ] {
            let yaml = FIXTURE.replace("  outputs: [OUT]", &format!("{invalid}  outputs: [OUT]"));
            assert!(DeviceDescriptor::from_yaml(&yaml).is_err());
        }
    }

    #[test]
    fn a_descriptor_with_no_rules_is_refused() {
        let desc = DeviceDescriptor::from_yaml(
            "type: t\nbehavior:\n  primitive: gpio_device\n  pins: { A: a_pin }\n",
        )
        .unwrap();
        let err = validate_descriptor(&desc).unwrap_err();
        assert!(err.to_string().contains("no `rules:`"), "{err}");
    }

    #[test]
    fn a_rule_naming_an_undeclared_pin_is_a_load_error() {
        let desc = DeviceDescriptor::from_yaml(
            r#"
type: t
behavior:
  primitive: gpio_device
  pins: { A: a_pin }
  rules:
    - on: { pin: A, edge: rising }
      do: [ { pin: NOPE, level: 1 } ]
"#,
        )
        .unwrap();
        let err = validate_descriptor(&desc).unwrap_err();
        assert!(format!("{err:#}").contains("NOPE"), "{err:#}");
    }

    #[test]
    fn a_malformed_guard_is_a_load_error_naming_the_rule() {
        let desc = DeviceDescriptor::from_yaml(
            r#"
type: t
behavior:
  primitive: gpio_device
  pins: { A: a_pin }
  outputs: [B]
  rules:
    - on: { pin: A, edge: rising }
      when: "reg(X) $"
      do: [ { pin: B, level: 1 } ]
"#,
        )
        .unwrap();
        let err = validate_descriptor(&desc).unwrap_err();
        let text = format!("{err:#}");
        assert!(text.contains("rules[0].when"), "{text}");
    }

    #[test]
    fn lm393_moisture_dout_tracks_moisture_vs_threshold() {
        let desc = DeviceDescriptor::embedded("lm393-moisture")
            .unwrap()
            .expect("lm393-moisture is embedded");
        validate_descriptor(&desc).expect("descriptor validates");
        let mut dev = DeclarativeGpioDevice::new(
            "moist".into(),
            &desc,
            Vec::new(),
            vec![BoundPin {
                role: "DOUT".into(),
                addr: 0x2000,
                bit: 0,
            }],
            16_000_000,
            super::super::declarative_i2c::owned_channels(&desc),
        )
        .expect("constructs");
        let mut pads = FakePads::default();

        // Default moisture 0 (dry) → pin_defaults DOUT HIGH; service flushes.
        dev.service(&mut pads, 0);
        assert_eq!(
            pads.output_bit(0x2000, 0),
            Some(true),
            "dry default → DOUT HIGH"
        );

        // Acc "moisture DOUT HIGH" → moisture 0 stays HIGH.
        SimInput::set_input(&mut dev, "moisture", 0.0).unwrap();
        dev.service(&mut pads, 1);
        assert_eq!(
            pads.output_bit(0x2000, 0),
            Some(true),
            "moisture 0 → DOUT HIGH"
        );

        // Just under the fixed 50 % threshold stays dry.
        SimInput::set_input(&mut dev, "moisture", 49.0).unwrap();
        dev.service(&mut pads, 2);
        assert_eq!(
            pads.output_bit(0x2000, 0),
            Some(true),
            "moisture 49 → DOUT HIGH"
        );

        // At/above threshold → wet → DOUT LOW (Acc "moisture DOUT LOW" → 100).
        SimInput::set_input(&mut dev, "moisture", 50.0).unwrap();
        dev.service(&mut pads, 3);
        assert_eq!(
            pads.output_bit(0x2000, 0),
            Some(false),
            "moisture 50 → DOUT LOW"
        );

        SimInput::set_input(&mut dev, "moisture", 100.0).unwrap();
        dev.service(&mut pads, 4);
        assert_eq!(
            pads.output_bit(0x2000, 0),
            Some(false),
            "moisture 100 → DOUT LOW"
        );

        // Back to dry.
        SimInput::set_input(&mut dev, "moisture", 0.0).unwrap();
        dev.service(&mut pads, 5);
        assert_eq!(
            pads.output_bit(0x2000, 0),
            Some(true),
            "moisture 0 again → DOUT HIGH"
        );
    }
}
