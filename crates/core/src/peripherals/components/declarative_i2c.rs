// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

//! Generic **declarative I²C device** — one engine device driven entirely by a
//! datasheet-shaped [`labwired_config::I2cSpec`], so a new I²C sensor that fits
//! the two covered wire-protocol shapes is a YAML file with zero Rust.
//!
//! The two shapes mirror the two hand-written reference families the engine was
//! proven byte-compatible with:
//!   * **register-pointer** (`registers:`) — the master writes a 1-byte pointer
//!     then streams a fixed-width LE/BE word; rw registers accumulate + echo the
//!     master's writes. An opt-in descriptor field handles parts that commit an
//!     MSB-only update when a wider big-endian write ends after one data byte.
//!     This is the VEML7700 protocol (`configs/devices/veml7700.yaml`).
//!   * **command** (`commands:`) — the master writes a 16-bit big-endian
//!     command, then reads N words each followed by a CRC-8 byte. This is the
//!     Sensirion protocol ([`super::scd41`]).
//!
//! A descriptor is exactly one shape (registers XOR commands). Measurements are
//! externally driven through the ONE stimulus contract,
//! [`crate::sim_input::SimInput`]: `metadata.inputs` defines the channels, and
//! register/response `source:` keys read the current slot value and apply the
//! declared linear `encode` (+ optional register-bit-field `scale_from`). No
//! expression language, no per-device code — every YAML field is meaningful to
//! someone reading only the part datasheet.
//!
//! **Delay gating.** A command's `delay_us` gates its response on simulated
//! wall-clock, advanced through the [`crate::peripherals::i2c::I2cDevice::advance_time_us`]
//! hook — the same hook the trait documents ("a bus master that knows the
//! elapsed wall-clock calls this on a slave immediately before servicing it").
//! Of the shipping controllers only the nRF54L TWIM currently drives that hook,
//! so command devices with `delay_us` are faithful on that bus; the reference
//! Sensirion models (scd41) chose always-ready responses for exactly this
//! reason. Reads before the delay elapses return not-ready bytes (`0xFF`),
//! matching how a Sensirion read past an empty response buffer reads.
//!
//! **Data-ready bits.** Register devices express the same conversion timing as
//! a status bit rather than a withheld response: a
//! [`labwired_config::DataReady`] rule names the start bit firmware writes, the
//! status bit the model drives, the datasheet conversion time, and the result
//! register whose read clears the flag. It is one primitive over data — the
//! VCNL4010 adopts it in YAML, and so can any part with the same
//! start/poll/read datasheet shape. Where a bus has no honest µs source
//! (STM32-class, ESP32-classic, nRF52) the bit degrades to always-set, i.e. the
//! always-ready constant these models used before the primitive existed.

use std::collections::HashMap;

use anyhow::{bail, Context, Result};
use labwired_config::{
    AddWrap, AddressRemap, AutoIncrement, Crc8Covers, Crc8Spec, DataReady, DeviceDescriptor,
    Endian, Event, FrameSpec, I2cAccess, I2cCommand, I2cRegister, I2cSpec, I2cStreamResponse,
    IndexedTable, ObservableSpec, ReadComplete, ResponseWord, StateAssignment, UpdateRule,
};

use super::declarative_expr::{compile_derived, eval_derived, CompiledDerived};
use super::declarative_regs::{
    apply_timing_action, apply_write, apply_write_masked, calendar_set, civil_from_unix,
    decode_raw, decode_write, encode_raw, encode_raw_bits, observe, pack, pack_wide, read_clears,
    register_read_bytes, unix_from_civil, unpack, validate_timers, write_is_translated, TimerBank,
};
use super::rule_machine::{RuleCtx, RuleMachine};
use crate::peripherals::i2c::I2cDevice;
use crate::peripherals::noise::ChannelNoise;
use crate::sim_input::{InputChannel, SimInput, SimInputError};

/// CRC-8 with an arbitrary polynomial + init, no final XOR — the one CRC-8
/// implementation in the engine. With `poly = 0x31`, `init = 0xFF` it produces
/// the Sensirion framing CRC (asserted against an independent reference in
/// tests).
fn crc8(data: &[u8], poly: u8, init: u8) -> u8 {
    let mut crc = init;
    for &byte in data {
        crc ^= byte;
        for _ in 0..8 {
            if (crc & 0x80) != 0 {
                crc = (crc << 1) ^ poly;
            } else {
                crc <<= 1;
            }
        }
    }
    crc
}

/// Whether `stored` (the start register after a write) leaves `rule` started:
/// any `start_mask` bit set, or with `start_value` the masked bits equal to it.
fn rule_started(rule: &DataReady, stored: u32) -> bool {
    let enabled = rule.clear_on_read_all.is_empty()
        || rule
            .clear_on_read_all
            .iter()
            .any(|result| result.enable_mask == 0 || stored & result.enable_mask != 0);
    enabled && rule_selected(rule, stored)
}

fn rule_selected(rule: &DataReady, stored: u32) -> bool {
    match rule.start_value {
        Some(value) => stored & rule.start_mask == value,
        None => stored & rule.start_mask != 0,
    }
}

/// Time from a start to its result, given the start register's value.
fn conversion_us(rule: &DataReady, stored: u32, registers: &HashMap<String, u32>) -> u64 {
    let period = rule.period.as_ref().filter(|p| stored & p.mode_mask != 0);
    period.map_or(rule.conversion_us, |p| {
        let count = registers.get(&p.register).copied().unwrap_or(0);
        rule.conversion_us
            .max(u64::from(count).saturating_mul(p.unit_us))
    })
}

fn required_reads(rule: &DataReady, stored: u32) -> u32 {
    rule.clear_on_read_all
        .iter()
        .enumerate()
        .fold(0, |mask, (slot, result)| {
            mask | if result.enable_mask == 0 || stored & result.enable_mask != 0 {
                1 << slot
            } else {
                0
            }
        })
}

/// Where one [`DataReady`] rule's conversion currently stands. See the
/// lifecycle on [`DataReady`]; `Converting` carries the simulated-µs deadline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DataReadyState {
    /// No conversion has been started (power-on), or the flag was cleared by a
    /// result read and the start bits were no longer set.
    Idle,
    /// A conversion is in flight; the flag sets once `elapsed_us` reaches this.
    Converting(u64),
    /// The conversion finished: the status bit reads set.
    Ready,
}

/// The generic device. Constructed from a [`DeviceDescriptor`] whose
/// `behavior.i2c` supplies the wire protocol.
pub struct GenericI2cDevice {
    address: u8,
    /// Register-mode registers (empty in command mode).
    registers: Vec<I2cRegister>,
    /// Command-mode commands (empty in register mode).
    commands: Vec<I2cCommand>,
    /// Byte-stream pattern-response rules (empty outside stream mode).
    stream_responses: Vec<I2cStreamResponse>,
    /// Idle byte returned past the end of a queued stream reply.
    stream_idle_byte: u8,
    /// Longest `match_bytes` pattern length in `stream_responses` (caps write_buf).
    stream_max_pattern_len: usize,
    /// CRC-8 framing for command responses.
    crc8: Option<Crc8Spec>,
    command_mode: bool,
    /// Command-code width in bytes (1 or 2). A command dispatches once the
    /// master has written this many bytes.
    code_width: usize,

    /// Measurement slots keyed by input-channel key (engineering units).
    slots: HashMap<String, f64>,
    /// Current stored value per register name (rw writes + resets). Also the
    /// source a `scale_from` reads its selecting bit-field from.
    reg_values: HashMap<String, u32>,

    /// Selected register pointer for the current transaction. `u16` because a
    /// `pointer_width: 2` device addresses a 16-bit space; a 1-byte-pointer
    /// device never leaves 0x00..=0xFF (see `pointer_span`).
    pointer: Option<u16>,
    /// Bytes the master has written this transaction.
    write_buf: Vec<u8>,
    /// Bytes queued for the master to read; drained by `read`.
    read_buf: Vec<u8>,
    /// The last dispatched command, when it is `continuous`: each new read
    /// phase rebuilds `read_buf` from the current inputs.
    continuous_cmd: Option<u16>,
    read_idx: usize,
    /// Register mode: whether `read_buf` has been latched for this read phase.
    latched: bool,
    /// Failure belongs to the queued/latched response, independently of later
    /// observations made by diagnostic accessors.
    response_failed: bool,

    /// Accumulated simulated wall-clock (µs) for `delay_us` gating.
    elapsed_us: u64,
    /// A delayed response withheld until `elapsed_us >= ready_at_us`.
    pending: Option<Vec<u8>>,
    ready_at_us: u64,
    /// Declared state variables (`behavior.i2c.state`) and their live values.
    /// Empty for every part that declares none, so `set_state`/`response_when`
    /// are the only code that ever consults it.
    state: HashMap<String, u16>,
    /// Assignments that take their value from the PARAMETER word the master is
    /// about to write after the command code (see `StateAssignment::param`).
    /// Armed at dispatch, applied when that word lands.
    pending_state_param: Option<Vec<StateAssignment>>,
    /// True after the owning controller forwards a nonzero simulated-time
    /// advance through I2cDevice::advance_time_us. Legacy read-driven readiness
    /// uses a compatibility fallback until that first advance; subscribed
    /// conversions complete against their elapsed-time deadline.
    time_source_seen: bool,

    /// `data_ready` rules and their per-rule conversion state (parallel Vecs,
    /// one state per rule). Empty ⇒ every data-ready code path short-circuits,
    /// so devices that declare none are untouched.
    data_ready: Vec<DataReady>,
    dr_state: Vec<DataReadyState>,
    /// Acknowledged result slots for opt-in all-enabled-result rules.
    dr_reads: Vec<u32>,
    /// Enabled result slots captured for a conversion. A later idle write
    /// cannot silently change which completed results still need reading.
    dr_required: Vec<u32>,
    /// Only conversions explicitly referenced by a data-ready event are
    /// promoted autonomously. Existing read-driven rules remain unchanged.
    dr_event_subscribed: Vec<bool>,

    /// Currently selected register bank, and the pointer whose write selects it.
    /// `page_register: None` ⇒ a flat map and `page` stays 0 forever, so every
    /// device written before banks existed decodes exactly as it did.
    page: u8,
    page_register: Option<u16>,

    /// Indexed readout ports and their per-port fetch state (parallel Vecs).
    /// Empty ⇒ every indexed-table code path short-circuits.
    indexed_tables: Vec<IndexedTable>,
    it_state: Vec<DataReadyState>,

    /// Register-pointer-mode pointer mask (applied to the assembled pointer).
    /// 0xFF ⇒ no masking for a 1-byte pointer (the default; TMP102 uses 0x03).
    reg_pointer_mask: u16,
    /// Bytes the master writes to select an address, big-endian (1 or 2). See
    /// [`labwired_config::I2cSpec::pointer_width`]. Applies to BOTH the named
    /// register map and the byte-addressable register file.
    pointer_width: u8,
    /// Page size a sequential WRITE wraps within, for a memory-like part. See
    /// [`labwired_config::I2cSpec::write_page`].
    write_page: Option<u16>,
    /// Whether a terminated register write containing only the first data
    /// byte updates the MSB of a wider big-endian word.
    update_msb_on_short_write: bool,
    /// Register-pointer-mode self-driving update rules (e.g. TMP102 drift).
    updates: Vec<UpdateRule>,
    /// Pointerless wire shape (`pointer_bytes: 0`): the part has ONE register
    /// at address 0 and every byte on the wire is its data. See
    /// [`I2cSpec::pointer_bytes`].
    reg_pointerless: bool,
    /// Register-pointer-mode byte-wise pointer auto-increment. False ⇒ the
    /// pointer latches one register and reads past its width return 0xFF, which
    /// is what every device written before this behaved like.
    reg_auto_increment: bool,
    /// Byte driven for an auto-increment address no register covers.
    reg_unmapped_byte: u8,

    /// **Byte-addressable register-file** mode state. `Some` ⇒ this device is a
    /// register-file device (PCA9685-style); the register/command fields above
    /// are unused. `None` ⇒ a register-pointer or command device.
    file: Option<Vec<u8>>,
    /// PCA9685 LED register bytes currently committed to its outputs.
    /// Register reads still see the live file while OCH=0 stages changes.
    pca9685_led_output: Option<Box<[u8; 64]>>,
    // Global channel writes have effects that this output model does not yet emulate.
    pca9685_global_output_unknown: bool,
    // EXTCLK cannot switch back to the internal oscillator without reset.
    pca9685_external_clock_unknown: bool,
    // Invalid prescaler writes are not modeled; a later legal write restores it.
    pca9685_prescale_unknown: bool,
    /// LED bytes written since the previous OCH=1 channel update. The
    /// datasheet does not specify whether partial writes survive START/STOP;
    /// this model retains them until the channel updates or OCH=0 STOP.
    pca9685_ack_written: [u8; 16],
    file_pointer: u16,
    file_writes_since_frame: u32,
    file_pointer_mask: u16,
    file_first_write_sets_pointer: bool,
    file_auto_increment: AutoIncrement,
    /// Engineering-unit observables derived from the register file.
    observables: Vec<ObservableSpec>,

    /// Discovery metadata owned by this device, independent of its kit.
    channels: std::borrow::Cow<'static, [InputChannel]>,
    /// system.yaml `external_devices` id, stamped at attach.
    component_id: Option<String>,

    /// Seeded per-channel noise states, keyed by channel key, built from the
    /// `noise_sigma` / `bias` / `thermal_tau_s` input keys. Empty ⇒ the read
    /// path stays byte-identical to pre-noise behavior.
    noise: HashMap<String, ChannelNoise>,
    /// Noise-applied slot view cached for the duration of one register word in
    /// auto-increment mode, so every byte of a word carries ONE observation.
    /// `None` ⇒ resample on the next word (or on the next read phase).
    observed: Option<Result<HashMap<String, f64>>>,

    /// Free-running device timers (`behavior.timers`), advanced by
    /// `advance_time_us`. Empty ⇒ every timer code path short-circuits.
    timers: TimerBank,

    /// `behavior.derived` compiled once at load: named values computed from the
    /// stimulus channels on every read (see `declarative_expr`). Empty ⇒ the
    /// slot view is exactly what it was before derived channels existed.
    derived: Vec<CompiledDerived>,
    /// Latest observed arithmetic failure; cleared by a successful observation.
    evaluation_fault: std::cell::RefCell<Option<String>>,
    /// Hybrid auto-increment jumps (`I2cSpec.auto_increment_map`). Empty ⇒ the
    /// pointer always steps by one.
    auto_increment_map: Vec<AddressRemap>,
    /// The declared input specs, kept whole so `seed_from_config` can hand
    /// them to the ONE seeding rule
    /// ([`labwired_config::seeded_channel_values`]) instead of restating half
    /// of it here — see `seed_from_config`.
    seed_specs: Vec<labwired_config::InputSpec>,
    /// **Tier 2**: the part's states, variables, FIFOs and output pins (see
    /// [`RuleMachine`]). `None` ⇒ the descriptor declares none of it, and every
    /// rule code path below short-circuits — which is what keeps every Tier-1
    /// device's transcript byte-identical. Note it holds no timer state of its
    /// own: `timers` above is the ONE clock, and a rule listens for the events
    /// it fires.
    rules: Option<RuleMachine>,
    /// Compiled `behavior.metrics` expressions evaluated on demand.
    metrics: std::collections::BTreeMap<String, labwired_config::expr::Expr>,
    /// Optional register+mask that resets registers, rules, timers and pointer.
    soft_reset: Option<labwired_config::I2cSoftResetSpec>,
    /// The byte a command device answers while a delayed response is pending
    /// (see [`labwired_config::I2cSpec::not_ready_byte`]). 0xFF ⇒ open bus.
    not_ready_byte: u8,
    /// Message framing, when the part declares any (see [`FrameSpec`]).
    frames: Option<FrameSpec>,
    /// The frame's own MOSI bytes, for `frame_byte(N)`. Same field, same
    /// contract and same reason as the SPI twin — a framed part must be able to
    /// read its whole message, not only the byte that closed it.
    frame_buf: Vec<u8>,
    /// The last byte pushed CLOSED a frame; the next one starts a new buffer.
    frame_closed: bool,
    /// Bytes the master has written since the last `frame` event, for a
    /// [`FrameSpec`] with a fixed `length`. Reset by every frame boundary.
    frame_bytes: u16,
}

impl GenericI2cDevice {
    /// Latest observed derived-channel failure, if the device has not recovered.
    pub fn evaluation_fault(&self) -> Option<String> {
        self.evaluation_fault.borrow().clone()
    }

    fn record_evaluation(&self, result: &Result<()>) {
        let next = result.as_ref().err().map(|error| format!("{error:#}"));
        let mut fault = self.evaluation_fault.borrow_mut();
        if *fault != next {
            if let Some(message) = &next {
                tracing::warn!(component = ?self.component_id, %message, "derived channel evaluation failed");
            }
            *fault = next;
        }
    }

    /// Build from a descriptor and an owned or static channel table.
    pub fn from_descriptor(
        descriptor: &DeviceDescriptor,
        address: u8,
        channels: std::borrow::Cow<'static, [InputChannel]>,
    ) -> Result<Self> {
        validate_descriptor(descriptor)?;
        let spec = descriptor
            .behavior
            .i2c
            .as_ref()
            .context("declarative i2c device is missing behavior.i2c")?;

        let address = if address == 0 {
            spec.default_address
        } else {
            address
        };

        // Seed measurement slots from the declared input defaults.
        let mut slots = HashMap::new();
        if let Some(meta) = &descriptor.metadata {
            for input in &meta.inputs {
                slots.insert(input.key.clone(), input.default.unwrap_or(0.0));
            }
        }
        // Seed every register to its reset value so a scale_from / storage read
        // (or a self-driving `add_wrap` update) before any write observes the
        // power-on state.
        let reg_values = spec
            .registers
            .iter()
            .map(|r| (r.name.clone(), r.reset))
            .collect();

        // Byte-addressable register-file mode: allocate the file (at its
        // power-on `fill` — an erased EEPROM cell reads 0xFF, not 0) and stamp
        // the sparse resets over it.
        let file = spec.register_file.as_ref().map(|rf| {
            let mut regs = vec![rf.fill.unwrap_or(0); rf.size];
            for (&off, &v) in &rf.reset {
                if let Some(slot) = regs.get_mut(off as usize) {
                    *slot = v;
                }
            }
            regs
        });
        let (file_pointer_mask, file_first_write_sets_pointer, file_auto_increment) =
            match &spec.register_file {
                Some(rf) => (
                    rf.pointer_mask,
                    rf.first_write_after_start_sets_pointer,
                    rf.auto_increment.clone(),
                ),
                None => (0xFF, true, AutoIncrement::Never),
            };

        // A 2-byte pointer masks to the whole 16-bit space by default; a 1-byte
        // pointer to 0xFF, which is what every device predating this had.
        let pointer_width = spec.pointer_width.max(1);
        let default_pointer_mask = if pointer_width >= 2 { 0xFFFF } else { 0x00FF };

        let dr_required = spec
            .data_ready
            .iter()
            .map(|rule| {
                let reset = spec
                    .registers
                    .iter()
                    .find(|r| r.name == rule.start_register)
                    .map_or(0, |r| r.reset);
                required_reads(rule, reset)
            })
            .collect();
        // Only the exact built-in behavior establishes PCA9685 register
        // semantics; unrelated declarative models may reuse observable names.
        let pca9685_led_output = if descriptor.r#type == "pca9685"
            && matches!(
                (serde_json::to_value(&descriptor.behavior), serde_json::to_value(&PCA9685_KIT.descriptor.behavior)),
                (Ok(actual), Ok(builtin)) if actual == builtin
            ) {
            file.as_ref().and_then(|f| f.get(0x06..0x46)).map(|leds| {
                let mut output = Box::new([0; 64]);
                output.copy_from_slice(leds);
                output
            })
        } else {
            None
        };
        let stream_max_pattern_len = spec
            .stream_responses
            .iter()
            .map(|r| r.match_bytes.len())
            .max()
            .unwrap_or(0);
        let mut device = Self {
            address,
            registers: spec.registers.clone(),
            commands: spec.commands.clone(),
            stream_responses: spec.stream_responses.clone(),
            stream_idle_byte: spec.stream_idle_byte.unwrap_or(0x00),
            stream_max_pattern_len,
            crc8: spec.crc8,
            not_ready_byte: spec.not_ready_byte.unwrap_or(0xFF),
            command_mode: !spec.commands.is_empty(),
            code_width: spec.code_width as usize,
            slots,
            reg_values,
            // A pointerless part has nothing to select: register 0 is always
            // the target, from power-on and after every STOP.
            pointer: (spec.pointer_bytes == 0).then_some(0),
            write_buf: Vec::with_capacity(8),
            read_buf: Vec::new(),
            continuous_cmd: None,
            read_idx: 0,
            latched: false,
            response_failed: false,
            elapsed_us: 0,
            pending: None,
            ready_at_us: 0,
            state: spec
                .state
                .iter()
                .map(|s| (s.name.clone(), s.default))
                .collect(),
            pending_state_param: None,
            time_source_seen: false,
            dr_state: vec![DataReadyState::Idle; spec.data_ready.len()],
            dr_reads: vec![0; spec.data_ready.len()],
            dr_required,
            dr_event_subscribed: spec
                .data_ready
                .iter()
                .map(|conversion| {
                    descriptor.behavior.rules.iter().any(|rule| {
                        matches!(
                            &rule.on, Event::DataReady { name } if name == &conversion.name
                        )
                    })
                })
                .collect(),
            data_ready: spec.data_ready.clone(),
            page: 0,
            page_register: spec.page_register,
            it_state: vec![DataReadyState::Idle; spec.indexed_tables.len()],
            indexed_tables: spec.indexed_tables.clone(),
            reg_pointer_mask: spec.pointer_mask.unwrap_or(default_pointer_mask),
            pointer_width,
            write_page: spec.write_page,
            update_msb_on_short_write: spec.update_msb_on_short_write,
            reg_pointerless: spec.pointer_bytes == 0,
            updates: spec.updates.clone(),
            reg_auto_increment: spec.auto_increment,
            reg_unmapped_byte: spec.unmapped_byte.unwrap_or(0xFF),
            file,
            pca9685_led_output,
            pca9685_global_output_unknown: false,
            pca9685_external_clock_unknown: false,
            pca9685_prescale_unknown: false,
            pca9685_ack_written: [0; 16],
            file_pointer: 0,
            file_writes_since_frame: 0,
            file_pointer_mask,
            file_first_write_sets_pointer,
            file_auto_increment,
            observables: spec.observables.clone(),
            channels,
            component_id: None,
            timers: TimerBank::new(&descriptor.behavior.timers),
            evaluation_fault: std::cell::RefCell::new(None),
            derived: compile_derived(
                &descriptor.behavior.derived,
                &descriptor
                    .metadata
                    .as_ref()
                    .map(|m| m.inputs.iter().map(|i| i.key.clone()).collect::<Vec<_>>())
                    .unwrap_or_default(),
            )?,
            auto_increment_map: spec.auto_increment_map.clone(),
            seed_specs: descriptor
                .metadata
                .as_ref()
                .map(|m| m.inputs.clone())
                .unwrap_or_default(),
            noise: descriptor
                .metadata
                .as_ref()
                .map(|meta| {
                    meta.inputs
                        .iter()
                        .filter(|i| {
                            i.noise_sigma.is_some() || i.bias.is_some() || i.thermal_tau_s.is_some()
                        })
                        .map(|i| {
                            (
                                i.key.clone(),
                                ChannelNoise::new(
                                    0,  // run seed: 0 is still fully deterministic
                                    "", // re-keyed with the component id at attach
                                    &i.key,
                                    i.noise_sigma.unwrap_or(0.0),
                                    i.bias.unwrap_or(0.0),
                                    i.thermal_tau_s,
                                ),
                            )
                        })
                        .collect()
                })
                .unwrap_or_default(),
            observed: None,
            rules: RuleMachine::from_behavior(&descriptor.behavior)?,
            metrics: descriptor
                .behavior
                .metrics
                .iter()
                .map(|(k, s)| Ok((k.clone(), labwired_config::expr::Expr::parse(s)?)))
                .collect::<Result<_>>()?,
            soft_reset: spec.soft_reset.clone(),
            frames: descriptor.behavior.frames.clone(),
            frame_bytes: 0,
            frame_buf: Vec::new(),
            frame_closed: false,
        };
        // Resolve any field-driven timer period against the RESET register
        // file, so a part whose rate register powers up at something other
        // than its `period_us` ticks correctly before firmware writes anything.
        // The DS3231 is exactly that: CONTROL powers up at 0x1C, whose RS bits
        // select 8.192 kHz, not the 1 Hz a constant would have assumed.
        if device.derived.iter().any(CompiledDerived::is_exact) {
            eval_derived(&device.derived, &mut device.slots.clone())
                .context("invalid default input evaluation")?;
        }
        device.refresh_field_driven_periods();
        Ok(device)
    }

    /// The slot view a read observes: seeded noise applied to the channels that
    /// declare it — one sample per channel per call, so a register word is a
    /// single observation, matching how firmware experiences a noisy sensor.
    /// Thermal lag uses the same accumulated µs source as `delay_us` gating;
    /// buses without an honest µs source get noise+bias but no lag.
    fn observed_slots(&mut self) -> Result<HashMap<String, f64>> {
        let mut view = if self.noise.is_empty() {
            self.slots.clone()
        } else {
            let now = self.time_source_seen.then_some(self.elapsed_us);
            self.slots
                .iter()
                .map(|(k, &v)| {
                    let v = match self.noise.get_mut(k) {
                        Some(n) if !n.is_noop() => n.sample(v, now),
                        _ => v,
                    };
                    (k.clone(), v)
                })
                .collect()
        };
        // Derived channels are computed from the OBSERVED values, so a derived
        // quantity is a function of what the part measured (noise, bias and
        // thermal lag included) rather than of the noiseless stimulus behind it.
        let result = eval_derived(&self.derived, &mut view);
        self.record_evaluation(&result);
        result?;
        Ok(view)
    }

    /// Read a named observable channel in engineering units (e.g. the PCA9685
    /// `servo_angle` for a channel). Mirrors `IrCore::observable`; only
    /// register-file devices declare observables, so this returns `None` for
    /// register-pointer / command devices.
    /// The word a master would read out of a named register RIGHT NOW,
    /// sign-extended when the register is `signed:`.
    ///
    /// This is the readback a Rust or wasm consumer used to get by downcasting
    /// to a concrete hand-written model and calling its `sample()`. A part that
    /// becomes a descriptor has no concrete type to downcast to, and there is
    /// no reason each port should invent one: the thing those callers actually
    /// wanted is the register value, which is the same question for every
    /// declarative part.
    ///
    /// Register-pointer (`registers:`) mode only — a register-file part has
    /// [`observable`](Self::observable) instead. `None` for an undeclared name.
    pub fn register_word(&self, name: &str) -> Option<i64> {
        let reg = self.registers.iter().find(|r| r.name == name)?;
        let mut view = self.slots.clone();
        if self.derived.iter().any(CompiledDerived::is_exact) {
            let result = eval_derived(&self.derived, &mut view);
            self.record_evaluation(&result);
            result.ok()?;
        }
        let raw = unpack(
            &register_read_bytes(reg, &view, &self.reg_values),
            reg.endian,
        );
        if !reg.signed {
            return Some(i64::from(raw));
        }
        let bits = 8 * u32::from(reg.width);
        if bits < 32 && raw & (1 << (bits - 1)) != 0 {
            return Some(i64::from(raw as i32 | !((1i32 << bits) - 1)));
        }
        Some(i64::from(raw))
    }

    /// Current engineering-unit value of a SimInput stimulus channel (the value
    /// last set via `set_input`, or the descriptor's declared default). `None`
    /// if the device has no such channel.
    ///
    /// The twin of [`GenericSpiDevice::input_value`](super::declarative_spi::GenericSpiDevice::input_value),
    /// and for the same reason: it lets a consumer read a ported device's
    /// stimulus without a concrete-type downcast. A test written the other way
    /// — `downcast_ref::<Vl53l1x>()` — answers `None` the day the part becomes
    /// a descriptor and turns green by measuring nothing.
    pub fn input_value(&self, key: &str) -> Option<f64> {
        self.slots.get(key).copied()
    }

    pub fn metric(&self, name: &str) -> Option<i64> {
        let expr = self.metrics.get(name)?;
        let ctx = I2cReadOnlyRuleCtx {
            registers: &self.registers,
            reg_values: &self.reg_values,
            slots: &self.slots,
        };
        Some(self.rules.as_ref()?.eval_expr(expr, &ctx))
    }

    pub fn observable(&self, name: &str, channel: u8) -> Option<f64> {
        if let Some(regs) = self.file.as_ref() {
            if let Some(obs) = self.observables.iter().find(|o| o.name == name) {
                return observe(regs, obs, channel);
            }
        }
        if channel == 0 {
            return self.metric(name).map(|v| v as f64);
        }
        None
    }

    /// Live auto-increment check for the register-file pointer, reading the
    /// enable field out of the current register image `regs`.
    fn file_ai_enabled(auto_increment: &AutoIncrement, regs: &[u8]) -> bool {
        match auto_increment {
            AutoIncrement::Always => true,
            AutoIncrement::Never => false,
            AutoIncrement::WhenFieldSet { addr, mask } => {
                regs.get(*addr as usize).is_some_and(|r| r & *mask != 0)
            }
        }
    }

    /// Whether a `read_complete` trigger names the register at `pointer`.
    fn trigger_matches(&self, rc: &ReadComplete, pointer: u16) -> bool {
        if rc.pointer == Some(pointer) {
            return true;
        }
        match (&rc.register, self.find_register(pointer)) {
            (Some(name), Some(reg)) => &reg.name == name,
            _ => false,
        }
    }

    /// Apply every `add_wrap` update whose `read_complete` trigger names the
    /// just-fully-read register at `pointer`, mutating the register's stored
    /// word (signed i16 semantics, matching the reference drift model).
    fn apply_read_complete_updates(&mut self, pointer: u16) {
        let actions: Vec<AddWrap> = self
            .updates
            .iter()
            .filter(|u| self.trigger_matches(&u.trigger.read_complete, pointer))
            .map(|u| u.action.add_wrap.clone())
            .collect();
        if actions.is_empty() {
            return;
        }
        let Some(name) = self.find_register(pointer).map(|r| r.name.clone()) else {
            return;
        };
        for a in actions {
            let cur = self.reg_values.get(&name).copied().unwrap_or(0) as u16 as i16;
            let mut v = cur.wrapping_add(a.add);
            if v > a.max {
                v = a.reset;
            }
            self.reg_values.insert(name.clone(), (v as u16) as u32);
        }
    }

    // ─── data_ready primitive ──────────────────────────────────────────────
    //
    // One write-triggered, time-gated status bit, driven entirely by the
    // declared [`DataReady`] rules. Every method here returns immediately when
    // no rule is declared, so devices without the primitive are byte-identical.

    /// Promote every conversion whose deadline the simulated clock has reached.
    /// Called before a register read latches, which is the only moment the
    /// state is observable.
    fn tick_data_ready(&mut self) {
        for state in &mut self.dr_state {
            if let DataReadyState::Converting(deadline) = *state {
                if self.elapsed_us >= deadline {
                    *state = DataReadyState::Ready;
                }
            }
        }
    }

    /// Whether rule `i`'s status bit currently reads set. Without an honest µs
    /// source the bit is always set — the documented holdout degradation.
    fn data_ready_set(&self, i: usize) -> bool {
        !self.time_source_seen || self.dr_state[i] == DataReadyState::Ready
    }

    /// The bits every declared rule contributes to a read of `register` — both
    /// `data_ready` conversion flags and `indexed_tables` fetch strobes.
    fn ready_overlay(&self, register: &str) -> u32 {
        let mut overlay = 0;
        for (i, rule) in self.data_ready.iter().enumerate() {
            if rule.ready_register == register && self.data_ready_set(i) {
                let required = self.dr_required[i];
                // A group with no enabled results reports no readiness.
                if rule.clear_on_read_all.is_empty() || required != 0 {
                    overlay |= rule.ready_mask;
                    for (slot, result) in rule.clear_on_read_all.iter().enumerate() {
                        if required & (1 << slot) != 0 && self.dr_reads[i] & (1 << slot) == 0 {
                            overlay |= result.ready_mask;
                        }
                    }
                }
            }
        }
        for (i, table) in self.indexed_tables.iter().enumerate() {
            if table.strobe_register == register && self.it_state[i] == DataReadyState::Ready {
                overlay |= table.strobe_mask;
            }
        }
        overlay
    }

    // ─── indexed_table primitive ───────────────────────────────────────────
    //
    // Write an index, arm the strobe, poll the strobe, read the latched word.
    // Every method returns immediately when no port is declared.

    /// Promote every fetch whose access time the simulated clock has reached.
    /// Called from the same places `tick_data_ready` is: just before a read is
    /// observable.
    fn tick_indexed_tables(&mut self) {
        for state in &mut self.it_state {
            if let DataReadyState::Converting(deadline) = *state {
                if self.elapsed_us >= deadline {
                    *state = DataReadyState::Ready;
                }
            }
        }
    }

    /// A write of `strobe_arm_value` to a port's strobe register arms a fetch:
    /// the strobe bits drop, the word at the current index is latched into the
    /// data register, and the strobe re-raises once `access_us` has elapsed.
    /// `written` is the RAW value the master put on the wire (not the
    /// `write_mask`-filtered store), because "the master wrote 0x00" is the
    /// event silicon reacts to.
    fn arm_indexed_tables(&mut self, register: &str, written: u32) {
        for i in 0..self.indexed_tables.len() {
            let table = &self.indexed_tables[i];
            if table.strobe_register != register || written != table.strobe_arm_value {
                continue;
            }
            let index = self
                .reg_values
                .get(&table.index_register)
                .copied()
                .unwrap_or(0) as u8;
            let word = table.entries.get(&index).copied().unwrap_or(0);
            let data_register = table.data_register.clone();
            let deadline = self.elapsed_us.saturating_add(table.access_us);
            self.reg_values.insert(data_register, word);
            self.it_state[i] = DataReadyState::Converting(deadline);
        }
    }

    /// Start every conversion whose start bits the master just left set in
    /// `register` (level-triggered — a driver re-issues the same on-demand bit
    /// for each reading). `stored` is the register's value AFTER the write.
    fn start_conversions(&mut self, register: &str, stored: u32) {
        for (i, rule) in self.data_ready.iter().enumerate() {
            if rule.start_register == register {
                if rule_started(rule, stored) {
                    self.dr_reads[i] = 0;
                    self.dr_required[i] = required_reads(rule, stored);
                    self.dr_state[i] =
                        DataReadyState::Converting(self.elapsed_us.saturating_add(conversion_us(
                            rule,
                            stored,
                            &self.reg_values,
                        )));
                } else if !rule.clear_on_read_all.is_empty() && rule_selected(rule, stored) {
                    // A selected new conversion with zero enabled results is
                    // empty, not a retained completed result from the old set.
                    self.dr_reads[i] = 0;
                    self.dr_required[i] = 0;
                    self.dr_state[i] = DataReadyState::Idle;
                } else if self.dr_event_subscribed[i]
                    && matches!(self.dr_state[i], DataReadyState::Converting(_))
                {
                    // A stopped in-flight conversion cannot report completion.
                    // Leave an already-ready result to its declared clear rules.
                    self.dr_state[i] = DataReadyState::Idle;
                }
            }
        }
    }

    /// Clear every status bit whose result register was just read, and restart
    /// the conversion when the start bits are still set (so a periodic /
    /// self-timed sketch keeps getting fresh data instead of stalling).
    fn clear_on_read(&mut self, register: &str) {
        for i in 0..self.data_ready.len() {
            let rule = &self.data_ready[i];
            let stored = self
                .reg_values
                .get(&rule.start_register)
                .copied()
                .unwrap_or(0);
            if !rule.clear_on_read_all.is_empty() {
                // Early reads cannot acknowledge a future conversion or delay
                // its deadline. The old any-result lifecycle is unchanged.
                if self.dr_state[i] != DataReadyState::Ready {
                    continue;
                }
                let required = self.dr_required[i];
                for (slot, result) in rule.clear_on_read_all.iter().enumerate() {
                    if result.register == register && required & (1 << slot) != 0 {
                        self.dr_reads[i] |= 1 << slot;
                    }
                }
                if required == 0 || self.dr_reads[i] & required != required {
                    continue;
                }
            } else if !rule.clear_on_read.iter().any(|r| r == register) {
                continue;
            }
            self.dr_reads[i] = 0;
            self.dr_state[i] = if rule_started(rule, stored) {
                self.dr_required[i] = required_reads(rule, stored);
                DataReadyState::Converting(self.elapsed_us.saturating_add(conversion_us(
                    rule,
                    stored,
                    &self.reg_values,
                )))
            } else {
                DataReadyState::Idle
            };
        }
    }

    /// Write one byte at `addr` on the byte-wise auto-increment path: merge it
    /// into the byte of the covering register it lands on, then — once the
    /// register's LAST byte has arrived — run the post-write side effects
    /// exactly once (bank select, acknowledge, conversion start, indexed-table
    /// arm, self-clearing "go" bits).
    /// The translated write: the wire word a master put on the bus turned into
    /// the word this register STORES.
    ///
    /// * `bcd:` — the nibbles are decoded to the integer the model keeps, so
    ///   every expression that reads the register (`reg()`, `field()`,
    ///   `scale_from`) is in decimal.
    /// * `calendar:` — the register is one civil field of the clock channel
    ///   named by `source:`, so the write RECOMPOSES that instant: this field
    ///   is replaced and the other six are left where they were. Without it a
    ///   `source`d register would be read-only and `RTClib::adjust()` — the
    ///   first call an RTC sketch makes — would do nothing at all.
    ///
    /// `write_mask` is applied in the WIRE domain (a plain AND on the word the
    /// master wrote) rather than as the usual keep-the-bits-outside-it merge:
    /// "keep the previous bit" has no meaning across a domain change, and what
    /// the datasheets mask here is a neighbouring flag (the DS3231 `CH` bit
    /// shares the seconds byte) that is not part of the number at all.
    fn commit_translated_write(&mut self, reg: &I2cRegister, written: u32) -> u32 {
        let wire = written & reg.write_mask.unwrap_or(u32::MAX);
        let decoded = decode_write(reg, wire);
        if let (Some(field), Some(src)) = (reg.calendar, reg.source.as_ref()) {
            let now = self.slots.get(src).copied().unwrap_or(0.0);
            let mut civil = civil_from_unix(now as i64);
            calendar_set(&mut civil, field, i64::from(decoded));
            self.slots
                .insert(src.clone(), unix_from_civil(civil) as f64);
        }
        decoded
    }

    fn write_byte_at(&mut self, addr: u16, data: u8) {
        // The bank select is answered before any register decode: it is what
        // decides which register the NEXT pointer means.
        if self.page_register == Some(addr) {
            self.page = data;
        }
        let Some(reg) = self.register_covering(addr) else {
            return;
        };
        if reg.access != I2cAccess::Rw {
            return;
        }
        let (name, endian, width, write_mask, self_clearing, on_write) = (
            reg.name.clone(),
            reg.endian,
            reg.width,
            reg.write_mask,
            reg.self_clearing,
            reg.on_write.unwrap_or(labwired_config::WriteAction::None),
        );
        // Taken before the mutation below so the borrow of the descriptor ends
        // here; `None` for the ordinary (untranslated) register, which is every
        // register that does not use `bcd:` or `calendar:`.
        let translated: Option<I2cRegister> = write_is_translated(reg).then(|| reg.clone());
        let idx = usize::from(addr - reg.addr);
        let prev = self.reg_values.get(&name).copied().unwrap_or(0);
        // Place the byte at its position in the word, honouring the declared
        // byte order, so a byte-wise burst reassembles the same word a
        // width-sized write would have stored.
        let shift = 8 * match endian {
            Endian::Be => u32::from(width) - 1 - idx as u32,
            Endian::Le => idx as u32,
        };
        // ONE byte lane arrives at a time here, so the datasheet write action
        // applies to that lane alone — a write-1-to-clear byte must not clear
        // bits in the bytes of the word the master has not written yet.
        // Narrowing the writable mask to the lane does that, and for a plain
        // store it is byte-identical to the merge this path always did.
        let lane = 0xFFu32 << shift;
        let raw = u32::from(data) << shift;
        let written = (prev & !lane) | raw;
        let stored = if let Some(reg) = translated {
            // A BCD / `calendar:` register's stored word is in a DIFFERENT
            // domain from the wire, so lane-merging it with `prev` would mix
            // nibbles into decimal. The wire word is assembled from the bytes
            // written so far and translated on the LAST byte; every register
            // that uses either key today is one byte wide, where there is no
            // intermediate state at all.
            let wire = (prev & !lane) | raw;
            if idx + 1 == usize::from(width) {
                self.commit_translated_write(&reg, wire)
            } else {
                wire
            }
        } else {
            apply_write_masked(on_write, prev, raw, write_mask.unwrap_or(u32::MAX) & lane)
        };
        self.reg_values.insert(name.clone(), stored);
        if idx + 1 != usize::from(width) {
            return; // mid-word: side effects fire once, on the last byte
        }
        if self.maybe_soft_reset(&name, written) {
            return;
        }
        if !self.data_ready.is_empty() {
            // Acknowledge first, then start — see the non-incrementing path.
            self.clear_on_write(&name);
            self.start_conversions(&name, stored);
        }
        if !self.indexed_tables.is_empty() {
            self.arm_indexed_tables(&name, written);
        }
        if !self.timers.is_empty() {
            self.timers.start_on_write(&name, stored, self.elapsed_us);
            self.refresh_field_driven_periods();
        }
        // A momentary "go" bit is gone by the time firmware can read it back:
        // the device has already acted on it (see `RegisterSpec::self_clearing`).
        if let Some(mask) = self_clearing {
            if stored & mask != 0 {
                self.reg_values.insert(name.clone(), stored & !mask);
            }
        }
        // Tier 2 LAST, so a rule sees the post-side-effect register.
        self.raise_and_settle(
            Event::Write {
                register: name,
                field: None,
            },
            i64::from(written),
        );
    }

    /// Store one byte into the single register of a pointerless part, then run
    /// the same post-write side effects a pointered write runs.
    fn write_pointerless(&mut self, data: u8) {
        let Some(reg) = self.find_register(0) else {
            return;
        };
        if reg.access != I2cAccess::Rw {
            return;
        }
        let (name, write_mask) = (reg.name.clone(), reg.write_mask);
        let written = u32::from(data);
        let stored = match write_mask {
            Some(mask) => {
                let prev = self.reg_values.get(&name).copied().unwrap_or(0);
                (prev & !mask) | (written & mask)
            }
            None => written,
        };
        self.reg_values.insert(name.clone(), stored);
        if !self.data_ready.is_empty() {
            self.clear_on_write(&name);
            self.start_conversions(&name, stored);
        }
        self.raise_and_settle(
            Event::Write {
                register: name,
                field: None,
            },
            i64::from(written),
        );
    }

    /// Parse descriptor YAML and retain its discovery channels with the device.
    pub fn from_yaml(yaml: &str, address: u8) -> Result<Self> {
        let descriptor = DeviceDescriptor::from_yaml(yaml)?;
        let channels = owned_channels(&descriptor);
        Self::from_descriptor(&descriptor, address, channels)
    }

    /// Override one channel's Gaussian noise sigma from a `config:` value (see
    /// [`labwired_config::InputSpec::noise_sigma_key`]). The channel's declared
    /// `bias` and `thermal_tau_s` are kept; a sigma of 0 removes the noise
    /// state entirely, so a placement that sets the key to 0 is byte-identical
    /// to one that never mentioned it.
    pub fn set_channel_noise_sigma(&mut self, key: &str, sigma: f64) {
        let id = self.component_id.clone().unwrap_or_default();
        match self.noise.get(key) {
            Some(n) => {
                let (bias, tau) = (n.bias(), n.tau_s());
                if sigma <= 0.0 && bias == 0.0 && tau.is_none() {
                    self.noise.remove(key);
                } else {
                    self.noise.insert(
                        key.to_string(),
                        ChannelNoise::new(0, &id, key, sigma, bias, tau),
                    );
                }
            }
            None if sigma > 0.0 => {
                self.noise.insert(
                    key.to_string(),
                    ChannelNoise::new(0, &id, key, sigma, 0.0, None),
                );
            }
            None => {}
        }
    }

    /// Seed a measurement slot's initial value from a `config:` override. Only
    /// keys that name a declared input channel take effect (others are ignored),
    /// so a descriptor's `config_keys` like `lux` seed the part's starting
    /// reading exactly as a hand-written kit's `config_f64("lux")` did.
    pub fn seed_input(&mut self, key: &str, value: f64) {
        if self.channels.iter().any(|c| c.key == key) {
            self.slots.insert(key.to_string(), value);
        }
    }

    /// Seed every declared input channel from an `external_devices` `config:`
    /// block, given a lookup for one key.
    ///
    /// A channel may name a DIFFERENT config key than its runtime key
    /// ([`labwired_config::InputSpec::config_key`]) — the MLX90614 kit this
    /// replaces took `surface_temp_c` in `config:` and served `surface_temp` as
    /// the runtime channel, and three shipped `system.yaml` files set the
    /// former. The channel key itself is still accepted, so a file written
    /// against either spelling works.
    ///
    /// Lives here rather than in the kit because BOTH attach paths need it: the
    /// `PeripheralKit` pass and `i2c_factory::build_i2c_device`, which is what a
    /// controller that only builds slaves (the ESP32-C3 I²C, nRF TWIM) calls.
    /// Seeding in one and not the other is how the same YAML would boot at two
    /// different temperatures depending on which MCU it hung off.
    /// A channel that came out of a `bits:` GROUP takes one bit of ONE integer
    /// instead of a float of its own — the 74HC165's `inputs: 165`. That rule
    /// lives in [`labwired_config::seeded_channel_values`], shared with the SPI
    /// primitive, because a part seeded on one bus and not the other is how the
    /// same YAML would boot with different switch positions depending on which
    /// controller it hung off.
    pub fn seed_from_config(&mut self, get: impl Fn(&str) -> Option<f64>) {
        let specs = self.seed_specs.clone();
        for (channel, value) in labwired_config::seeded_channel_values(&specs, &get) {
            self.seed_input(&channel, value);
        }
        // Keep placement noise configuration on the shared construction path:
        // one named knob may tune several channels, directly or behind a mux.
        for input in &specs {
            if let Some(sigma) = input.noise_sigma_key.as_deref().and_then(&get) {
                self.set_channel_noise_sigma(&input.key, sigma);
            }
        }
    }

    /// The pointer one address on, wrapped within the width the part's pointer
    /// actually has: a 1-byte pointer rolls 0xFF → 0x00 exactly as it did when
    /// the pointer was a `u8`, and a 2-byte pointer rolls at 0xFFFF.
    fn next_pointer(&self, ptr: u16) -> u16 {
        // A STREAM PORT holds the pointer (see `RegisterSpec::stream`). Checked
        // first and in this one place, so a read and a write cannot disagree
        // about whether the cursor moved.
        if self.find_register(ptr).is_some_and(|r| r.stream) {
            return ptr;
        }
        // Hybrid auto-increment: the pointer JUMPS rather than steps. Checked
        // before the step, and only here — an explicit pointer write never
        // passes through this function, which is what "only the auto-increment
        // path is remapped" means. See `I2cSpec::auto_increment_map`.
        if let Some(remap) = self.auto_increment_map.iter().find(|m| m.from == ptr) {
            return remap.to;
        }
        let span: u16 = if self.pointer_width >= 2 {
            0xFFFF
        } else {
            0x00FF
        };
        ptr.wrapping_add(1) & span
    }

    /// The write-pointer one byte on in a register FILE, honouring
    /// [`labwired_config::I2cSpec::write_page`]: a sequential write that runs
    /// off the end of a page wraps to the start of the SAME page rather than
    /// spilling into the next one. This is the real EEPROM behaviour a driver
    /// that writes a record across a page boundary trips over, and a model that
    /// only incremented would hide it. A page size that is not a power of two
    /// is handled by the modulo, so the field is not silently restricted.
    fn next_write_pointer(ptr: u16, write_page: Option<u16>) -> u16 {
        match write_page.filter(|p| *p > 1) {
            Some(page) => {
                let offset = ptr % page;
                (ptr - offset).wrapping_add((offset + 1) % page)
            }
            None => ptr.wrapping_add(1),
        }
    }

    /// The register at `addr` in the current bank. A bank-specific register wins
    /// over a bank-agnostic one at the same pointer, so a part can carry a flat
    /// core map plus a handful of aliased addresses.
    fn find_register(&self, addr: u16) -> Option<&I2cRegister> {
        self.registers
            .iter()
            .find(|r| r.addr == addr && r.page == Some(self.page))
            .or_else(|| {
                self.registers
                    .iter()
                    .find(|r| r.addr == addr && r.page.is_none())
            })
    }

    /// The register whose byte span COVERS `addr`, not just the one that starts
    /// there. Only auto-increment needs this: without it, walking into the
    /// second byte of a 2-byte register would look unmapped.
    fn register_covering(&self, addr: u16) -> Option<&I2cRegister> {
        let covers =
            |r: &&I2cRegister| addr >= r.addr && addr < r.addr.saturating_add(u16::from(r.width));
        self.registers
            .iter()
            .find(|r| covers(r) && r.page == Some(self.page))
            .or_else(|| {
                self.registers
                    .iter()
                    .find(|r| covers(r) && r.page.is_none())
            })
    }

    /// One byte of the address space, as auto-increment reads it: the byte the
    /// covering register drives (status overlay included), or `unmapped_byte`.
    ///
    /// When `addr` is the register's LAST byte, also returns its name and START
    /// address — the two things a post-word side effect needs. A mid-word byte
    /// reports `None` so clears and updates fire once per word, not per byte.
    fn byte_at(&self, addr: u16, slots: &HashMap<String, f64>) -> (u8, Option<(String, u16)>) {
        let Some(reg) = self.register_covering(addr) else {
            return (self.reg_unmapped_byte, None);
        };
        // A `fifo:` register serves the queue's OLDEST entry while the queue is
        // non-empty and falls through to its live `source:` when it is empty —
        // which is exactly what bypass mode is, with no second mode flag to
        // keep in step. Both read paths need it: this is the auto-increment
        // one (a burst that walks addresses), and the latch path below is the
        // pointer one.
        let raw = match self.fifo_word(reg) {
            Some(word) => pack(word as u32, reg.width, reg.endian),
            None => register_read_bytes(reg, slots, &self.reg_values),
        };
        let overlay = self.ready_overlay(&reg.name);
        let bytes = if overlay == 0 {
            raw
        } else {
            pack(unpack(&raw, reg.endian) | overlay, reg.width, reg.endian)
        };
        let idx = usize::from(addr - reg.addr);
        let byte = bytes.get(idx).copied().unwrap_or(self.reg_unmapped_byte);
        let done = idx + 1 == usize::from(reg.width);
        (byte, done.then(|| (reg.name.clone(), reg.addr)))
    }

    /// Write-1-to-clear: any write to a named register drops the ready bit.
    fn clear_on_write(&mut self, register: &str) {
        for i in 0..self.data_ready.len() {
            if !self.data_ready[i]
                .clear_on_write
                .iter()
                .any(|n| n == register)
            {
                continue;
            }
            if matches!(self.dr_state[i], DataReadyState::Ready) {
                // Start bits still set: a free-running part measures again.
                let rule = &self.data_ready[i];
                let stored = self
                    .reg_values
                    .get(&rule.start_register)
                    .copied()
                    .unwrap_or(0);
                self.dr_state[i] = if rule_started(rule, stored) {
                    self.dr_required[i] = required_reads(rule, stored);
                    DataReadyState::Converting(self.elapsed_us.saturating_add(conversion_us(
                        rule,
                        stored,
                        &self.reg_values,
                    )))
                } else {
                    DataReadyState::Idle
                };
            }
        }
    }

    fn find_command(&self, code: u16) -> Option<&I2cCommand> {
        self.commands.iter().find(|c| c.code == code)
    }

    /// Build the response bytes for a dispatched command (before delay gating).
    /// `slots` is the noise-applied observation view computed by the caller;
    /// `code` is the command the master wrote, which the SMBus PEC covers.
    fn build_response(&self, cmd: &I2cCommand, code: u16, slots: &HashMap<String, f64>) -> Vec<u8> {
        let transaction_pec = self
            .crc8
            .is_some_and(|c| c.covers == Crc8Covers::Transaction);
        // A byte-count checksum frames NOTHING per word: the answer bytes go out
        // as they are and ONE checksum follows them (see `Crc8Covers::Bytes`).
        let byte_count = match self.crc8.map(|c| c.covers) {
            Some(Crc8Covers::Bytes(n)) => Some(n),
            _ => None,
        };
        let mut out = Vec::new();
        // `response_when` picks the branch whose state conditions all hold;
        // otherwise the unconditional `response` list answers. A part that
        // declares neither behaves exactly as before.
        let response: &[ResponseWord] = cmd
            .response_when
            .iter()
            .find(|b| {
                b.when
                    .iter()
                    .all(|c| self.state.get(&c.name).copied().unwrap_or(0) == c.equals)
            })
            .map_or(cmd.response.as_slice(), |b| b.response.as_slice());
        for word in response {
            let bytes = Self::response_word_bytes(word, slots);
            match &self.crc8 {
                // CRC framing is per 16-bit word: the Sensirion read-buffer
                // shape, `[hi, lo, crc(hi, lo)]` repeated.
                Some(c) if !transaction_pec && byte_count.is_none() => {
                    for chunk in bytes.chunks(2) {
                        out.extend_from_slice(chunk);
                        out.push(crc8(chunk, c.poly, c.init));
                    }
                }
                _ => out.extend_from_slice(&bytes),
            }
        }
        // ONE checksum byte over the first N answer bytes. Load-time validation
        // guarantees `n <= out.len()`, so the slice cannot be a checksum over
        // bytes the part never sent.
        // A WRITE-ONLY command answers nothing, so there is nothing to
        // checksum — a trailing byte there would be a checksum of the empty
        // frame, which no datasheet asks for. Every command that DOES answer is
        // validated at load to be at least `n` bytes long.
        if let Some(n) = byte_count.filter(|_| !out.is_empty()) {
            let c = self.crc8.expect("byte_count implies a crc8 spec");
            out.push(crc8(&out[..usize::from(n)], c.poly, c.init));
        }
        // SMBus Packet Error Code: ONE byte at the end of the frame, computed
        // over the bytes the MASTER drove as well as the ones the slave
        // answered — `[addr·W, command, addr·R, data…]` (SMBus 3.1 §6.4.1,
        // MLX90614 §8.4.3). The address is the one this device is attached at,
        // so a part moved by `i2c_address:` still answers a PEC its driver
        // accepts. A `code_width: 1` opcode contributes its single byte, which
        // is the only form SMBus defines.
        if transaction_pec {
            let c = self.crc8.expect("transaction_pec implies a crc8 spec");
            let mut frame = Vec::with_capacity(out.len() + 4);
            frame.push(self.address << 1);
            if self.code_width >= 2 {
                frame.push((code >> 8) as u8);
            }
            frame.push((code & 0xFF) as u8);
            frame.push((self.address << 1) | 1);
            frame.extend_from_slice(&out);
            out.push(crc8(&frame, c.poly, c.init));
        }
        out
    }

    /// One response word's bytes on the wire.
    ///
    /// `fields:` is checked FIRST and assembles a **u64**, because a packed word
    /// may be wider than 32 bits and its fields may straddle byte boundaries —
    /// the AHT20's five bytes carrying a 20-bit humidity and a 20-bit
    /// temperature with a shared nibble. Everything else is the `u32` path every
    /// descriptor written before `fields:` existed takes, byte for byte.
    fn response_word_bytes(word: &ResponseWord, slots: &HashMap<String, f64>) -> Vec<u8> {
        // `float32:` sends an IEEE-754 binary32 verbatim (four bytes, no
        // `encode:` scaling — a float needs no fixed-point quantisation). Load
        // validation guarantees `width: 4`. `endian` is the byte order of that
        // same float, which some parts drive big-endian.
        if word.float32 {
            let value = if let Some(src) = &word.source {
                slots.get(src).copied().unwrap_or(0.0) as f32
            } else {
                f32::from_bits(word.const_value.unwrap_or(0))
            };
            let mut bytes = value.to_bits().to_be_bytes().to_vec();
            if word.endian == Endian::Le {
                bytes.reverse();
            }
            return bytes;
        }
        if !word.fields.is_empty() {
            let mut acc: u64 = 0;
            for f in &word.fields {
                let value = slots.get(&f.source).copied().unwrap_or(0.0);
                // The field's OWN bit width, rounded and saturated BEFORE
                // `shift` places it — the same call `register_read_bytes` makes,
                // so a field means the same thing in a register and in a
                // response.
                let raw = encode_raw_bits(
                    value,
                    f.encode.as_ref(),
                    1.0,
                    u32::from(f.width_bits),
                    f.signed,
                    (
                        f.encode.as_ref().and_then(|e| e.clamp_min),
                        f.encode.as_ref().and_then(|e| e.clamp_max),
                    ),
                );
                let mask = if f.width_bits >= 64 {
                    u64::MAX
                } else {
                    (1u64 << f.width_bits) - 1
                };
                acc |= (u64::from(raw) & mask) << u32::from(f.shift);
            }
            return pack_wide(acc, word.width, word.endian);
        }
        let raw = if let Some(src) = &word.source {
            let value = slots.get(src).copied().unwrap_or(0.0);
            encode_raw(value, word.encode.as_ref(), 1.0, word.width, false)
        } else {
            word.const_value.unwrap_or(0)
        };
        pack(raw, word.width, word.endian)
    }

    fn dispatch_command(&mut self, code: u16) {
        self.response_failed = false;
        self.read_buf.clear();
        self.read_idx = 0;
        self.pending = None;
        self.pending_state_param = None;
        self.continuous_cmd = None;
        let Some(cmd) = self.find_command(code) else {
            // Unknown command: no response queued (reads return 0xFF), matching
            // the Sensirion reference (scd41).
            return;
        };
        let cmd = cmd.clone();
        // Command-driven state, applied before the response is built so the
        // `response_when` branches already see this command's effect. Constant
        // assignments land now; `param: true` ones latch on the parameter word
        // the master writes next (see `write_inner`).
        for set in &cmd.set_state {
            if set.param {
                self.pending_state_param
                    .get_or_insert_with(Vec::new)
                    .push(set.clone());
            } else if let Some(to) = set.to {
                self.state.insert(set.name.clone(), to);
            }
        }
        self.continuous_cmd = cmd.continuous.then_some(code);
        // One observation per dispatched command: the whole response frame
        // (every word + CRC) is computed from a single noise-applied slot view.
        let Ok(slots) = self.observed_slots() else {
            self.response_failed = true;
            return;
        };
        let resp = self.build_response(&cmd, code, &slots);
        match cmd.delay_us {
            Some(us) if us > 0 => {
                self.pending = Some(resp);
                self.ready_at_us = self.elapsed_us + us;
            }
            _ => self.read_buf = resp,
        }
    }

    /// Close out a latched parameter: if the transaction ended without the
    /// master ever writing the parameter word (its `write_buf` is exactly the
    /// opcode), a state assignment that declared [`absent`] applies instead.
    ///
    /// [`absent`]: crate::config::peripherals::StateAssignment::absent
    fn absorb_absent_state_param(&mut self) {
        let Some(sets) = self.pending_state_param.take() else {
            return;
        };
        if self.write_buf.len() >= self.code_width + 2 {
            // The full parameter word arrived; `write_inner` already latched it
            // and disarmed this latch, so there is nothing to fall back to.
            return;
        }
        if self.write_buf.len() < self.code_width {
            return; // not even a command code on the wire
        }
        for set in sets {
            if let Some(absent) = set.absent {
                self.state.insert(set.name, absent);
            }
        }
    }
}

// ─── Tier 2: the rule machine's view of this device ────────────────────────

/// The [`RuleCtx`] a declarative I²C device hands its [`RuleMachine`].
///
/// It borrows the register file mutably and the register MAP and measurement
/// slots immutably, which is exactly the split a rule needs: a rule changes
/// stored words, and reads the map (for `bits:` names and `encode:`) without
/// being able to change it.
struct I2cRuleCtx<'a> {
    registers: &'a [I2cRegister],
    reg_values: &'a mut HashMap<String, u32>,
    input_specs: &'a [labwired_config::InputSpec],
    /// `&mut` because [`RuleCtx::set_input`] writes here — see that method.
    slots: &'a mut HashMap<String, f64>,
}

struct I2cReadOnlyRuleCtx<'a> {
    registers: &'a [I2cRegister],
    reg_values: &'a HashMap<String, u32>,
    slots: &'a HashMap<String, f64>,
}

impl RuleCtx for I2cReadOnlyRuleCtx<'_> {
    fn reg(&self, name: &str) -> Option<u32> {
        self.reg_values.get(name).copied()
    }
    fn set_reg(&mut self, _: &str, _: u32) {}
    fn field_bits(&self, r: &str, f: &str) -> Option<(u8, u32)> {
        let b = self
            .registers
            .iter()
            .find(|x| x.name == r)?
            .bits
            .iter()
            .find(|b| b.name == f)?;
        Some((b.shift, b.mask()))
    }
    fn reported(&self, name: &str) -> Option<i64> {
        let r = self.registers.iter().find(|x| x.name == name)?;
        Some(i64::from(unpack(
            &register_read_bytes(r, self.slots, self.reg_values),
            r.endian,
        )))
    }
    fn input_raw(&self, key: &str) -> f64 {
        self.slots.get(key).copied().unwrap_or(0.0)
    }
    fn input(&self, key: &str) -> i64 {
        self.input_raw(key).round() as i64
    }
    fn set_input(&mut self, _: &str, _: i64) {}
}

impl RuleCtx for I2cRuleCtx<'_> {
    fn reg(&self, name: &str) -> Option<u32> {
        // Declared-but-never-written registers still answer: they were seeded
        // to their reset value at construction.
        self.reg_values.get(name).copied()
    }

    fn set_reg(&mut self, name: &str, value: u32) {
        self.reg_values.insert(name.to_string(), value);
    }

    fn field_bits(&self, register: &str, field: &str) -> Option<(u8, u32)> {
        let reg = self.registers.iter().find(|r| r.name == register)?;
        let f = reg.bits.iter().find(|b| b.name == field)?;
        Some((f.shift, f.mask()))
    }

    fn reported(&self, name: &str) -> Option<i64> {
        let reg = self.registers.iter().find(|r| r.name == name)?;
        // The SAME function the read path uses, so a rule and the wire cannot
        // disagree about what a register says.
        //
        // The TRUTH slots, not the noisy ones: a rule reading a register twice
        // in one event must see one value, and a seeded sample belongs to a
        // wire read rather than to the part's internal arithmetic.
        let bytes = register_read_bytes(reg, self.slots, self.reg_values);
        let word = unpack(&bytes, reg.endian);
        if reg.signed {
            let bits = 8 * u32::from(reg.width);
            if bits < 32 && word & (1 << (bits - 1)) != 0 {
                return Some(i64::from(word as i32 | !((1i32 << bits) - 1)));
            }
        }
        Some(i64::from(word))
    }

    fn input_raw(&self, key: &str) -> f64 {
        self.slots.get(key).copied().unwrap_or(0.0)
    }

    fn input(&self, key: &str) -> i64 {
        let raw = self.slots.get(key).copied().unwrap_or(0.0);
        // `input(KEY)` is the value as the REGISTER would report it, so a rule
        // comparing against a register word compares like with like. When no
        // register sources the key there is no declared encoding and the honest
        // answer is the truncated engineering value.
        //
        // A `calendar:` register is NOT such an encoding: it reports one civil
        // FIELD of the instant, not the instant, so there is nothing to compare
        // like with like against. Borrowing its encode here would hand a rule
        // the BCD seconds of a clock where it asked for the Unix time — off by
        // eight orders of magnitude, and silently, because `0x99` is a
        // perfectly ordinary integer. Skipped, so such a channel falls to the
        // engineering value.
        match self
            .registers
            .iter()
            .find(|r| r.source.as_deref() == Some(key) && r.calendar.is_none())
        {
            Some(reg) => {
                let encoded = encode_raw(
                    raw,
                    reg.encode.as_ref(),
                    reg.source_scale.unwrap_or(1.0),
                    reg.width,
                    reg.signed,
                );
                if reg.signed {
                    // Sign-extend out of the register's width so arithmetic in a
                    // rule sees -1, not 0xFFFF.
                    let bits = 8 * u32::from(reg.width);
                    if bits < 32 && encoded & (1 << (bits - 1)) != 0 {
                        return i64::from(encoded as i32 | !((1i32 << bits) - 1));
                    }
                }
                i64::from(encoded)
            }
            None => {
                let input = self.input_specs.iter().find(|input| input.key == key);
                // Only an explicit scale defines a count to round to. Unscaled
                // engineering values keep the integer rule language's truncation.
                let Some(scale) = input.and_then(|input| input.expr_scale) else {
                    return raw as i64;
                };
                match input.map(|input| input.expr_precision).unwrap_or_default() {
                    labwired_config::InputPrecision::F64 => (raw * scale).round() as i64,
                    labwired_config::InputPrecision::F32 => {
                        ((raw as f32) * (scale as f32)).round() as i64
                    }
                }
            }
        }
    }

    fn set_input(&mut self, key: &str, value: i64) {
        // The exact inverse of `input` above, through the SAME register lookup
        // (a `calendar:` register skipped for the same reason), so a rule that
        // writes back what it read changes nothing.
        if !self.slots.contains_key(key) {
            return;
        }
        let engineering = match self
            .registers
            .iter()
            .find(|r| r.source.as_deref() == Some(key) && r.calendar.is_none())
        {
            Some(reg) => decode_raw(
                value,
                reg.encode.as_ref(),
                reg.source_scale.unwrap_or(1.0),
                reg.width,
            ),
            None => {
                let scale = self
                    .input_specs
                    .iter()
                    .find(|input| input.key == key)
                    .and_then(|input| input.expr_scale)
                    .unwrap_or(1.0);
                if scale == 0.0 {
                    0.0
                } else {
                    value as f64 / scale
                }
            }
        };
        self.slots.insert(key.to_string(), engineering);
    }
}

impl GenericI2cDevice {
    /// Raise a Tier-2 event at the rule machine. No-op — and no allocation —
    /// for a descriptor that declares no rules.
    ///
    /// The machine is moved out for the call so it can hold `&mut` on the
    /// register file while running actions. Nothing between the take and the
    /// put-back can observe the device, because `raise` takes `&mut self`.
    fn raise(&mut self, event: Event, written: i64) {
        let Some(mut machine) = self.rules.take() else {
            return;
        };
        {
            let mut ctx = I2cRuleCtx {
                registers: &self.registers,
                reg_values: &mut self.reg_values,
                input_specs: &self.seed_specs,
                slots: &mut self.slots,
            };
            machine.fire(&event, written, &mut ctx);
        }
        self.rules = Some(machine);
    }

    /// Fire a Tier-2 event and immediately apply any `timer:` action it queued.
    ///
    /// Separate from [`raise`](Self::raise) because the timer drive calls
    /// `raise` itself and must not re-enter the drain mid-walk; every other
    /// entry point goes through this one, so a rule that starts a conversion
    /// timer has it armed before the next bus byte.
    fn raise_and_settle(&mut self, event: Event, written: i64) {
        self.raise(event, written);
        let mut zero_timers = self.drain_timer_requests();
        for _ in 0..16 {
            let cur = std::mem::take(&mut zero_timers);
            if cur.is_empty() {
                break;
            }
            for name in cur {
                let Some(actions) = self.timers.pop_named_due(&name, self.elapsed_us) else {
                    continue;
                };
                for action in &actions {
                    apply_timing_action(action, &mut self.reg_values);
                }
                self.fill_fifos_on_timer(&name);
                self.raise(Event::Timer { name }, 0);
                zero_timers.extend(self.drain_timer_requests());
            }
        }
    }

    /// Close the frame the wire just completed: hand the machine the frame's
    /// BYTES, then raise the event. The SPI twin carries the argument for the
    /// ordering; it is the same one, on the other transport.
    fn close_frame(&mut self, written: i64) {
        let opcode = self.frames.as_ref().is_some_and(|f| f.opcode_byte);
        if self.rules.is_some() {
            let buf = std::mem::take(&mut self.frame_buf);
            if let Some(m) = self.rules.as_mut() {
                m.set_frame_bytes(&buf, opcode);
            }
            self.frame_buf = buf;
        }
        self.frame_closed = true;
        self.raise_and_settle(Event::Frame, written);
    }

    fn set_rule_time_us(&mut self, now_us: u64) {
        if let Some(m) = self.rules.as_mut() {
            m.set_time_us(now_us);
        }
    }

    /// Apply whatever `timer:` actions the rules queued to the ONE bank.
    /// Push one entry into every FIFO whose `fill.timer` is `name`, then
    /// reflect the new depth into the part's `count:` and `watermark:`
    /// registers.
    fn fill_fifos_on_timer(&mut self, name: &str) {
        let Some(mut machine) = self.rules.take() else {
            return;
        };
        {
            let mut ctx = I2cRuleCtx {
                registers: &self.registers,
                reg_values: &mut self.reg_values,
                input_specs: &self.seed_specs,
                slots: &mut self.slots,
            };
            if machine.fill_on_timer(name, &mut ctx) {
                machine.refresh_fifo_registers(&mut ctx);
            }
        }
        self.rules = Some(machine);
    }

    /// The FIFO component this register serves, if it has one and the queue is
    /// non-empty. `None` ⇒ the register serves its live `source:`, which is
    /// what bypass mode is.
    fn fifo_word(&self, reg: &I2cRegister) -> Option<i64> {
        let spec = reg.fifo.as_ref()?;
        self.rules.as_ref()?.fifo_peek(&spec.name, spec.slot)
    }

    /// Pop the entry a completed read of `reg` drains, and reflect the new
    /// depth. No-op for a register with no `fifo:`, or with `pop: false`.
    fn fifo_pop_after_read(&mut self, register: &str) {
        let Some(spec) = self
            .registers
            .iter()
            .find(|r| r.name == register)
            .and_then(|r| r.fifo.clone())
            .filter(|f| f.pop)
        else {
            return;
        };
        let Some(mut machine) = self.rules.take() else {
            return;
        };
        {
            let mut ctx = I2cRuleCtx {
                registers: &self.registers,
                reg_values: &mut self.reg_values,
                input_specs: &self.seed_specs,
                slots: &mut self.slots,
            };
            if machine.fifo_pop(&spec.name) {
                machine.refresh_fifo_registers(&mut ctx);
            }
        }
        self.rules = Some(machine);
    }

    /// Re-resolve every [`TimerPeriodFrom`](labwired_config::TimerPeriodFrom)
    /// against the register file. Called wherever a register write lands, and
    /// once after construction, because a rate register is exactly the thing
    /// firmware writes.
    ///
    /// Short-circuits on a part that declares no field-driven period, which is
    /// every descriptor written before the key existed — such a part pays one
    /// `any()` over its timer list and nothing else.
    fn refresh_field_driven_periods(&mut self) {
        if !self.timers.has_field_driven_period() {
            return;
        }
        let values = std::mem::take(&mut self.reg_values);
        let specs = self.registers.clone();
        let now = self.elapsed_us;
        self.timers.apply_period_from(
            now,
            &|name: &str| values.get(name).copied(),
            &|register: &str, field: &str| {
                specs.iter().find(|r| r.name == register).and_then(|r| {
                    r.bits
                        .iter()
                        .find(|b| b.name == field)
                        .map(|b| (b.shift, b.mask()))
                })
            },
        );
        self.reg_values = values;
    }

    fn drain_timer_requests(&mut self) -> Vec<String> {
        let mut zero_armed = Vec::new();
        let reqs = self
            .rules
            .as_mut()
            .map_or_else(Vec::new, RuleMachine::take_timer_requests);
        for (name, start, after_us) in reqs {
            if start {
                self.timers
                    .start_named_after(&name, self.elapsed_us, after_us);
                if after_us == Some(0) {
                    zero_armed.push(name);
                }
            } else {
                self.timers.stop_named(&name);
            }
        }
        zero_armed
    }

    /// A timer's EFFECTIVE period in µs, after any
    /// [`TimerPeriodFrom`](labwired_config::TimerPeriodFrom) has resolved
    /// against the register file.
    ///
    /// For tests and diagnostics: a field-driven rate is otherwise only
    /// observable by counting firings, and counting firings cannot tell a
    /// RESET value apart from a coincidence.
    pub fn timer_period_us(&self, name: &str) -> Option<u64> {
        self.timers.period_us_of(name)
    }

    /// Read-only view of the rule machine, for tests and diagnostics.
    pub fn rule_machine(&self) -> Option<&RuleMachine> {
        self.rules.as_ref()
    }

    fn maybe_soft_reset(&mut self, name: &str, written: u32) -> bool {
        let hit = self
            .soft_reset
            .as_ref()
            .is_some_and(|sr| sr.register == name && (written & sr.mask) != 0);
        if !hit {
            return false;
        }
        self.reg_values.clear();
        for reg in &self.registers {
            self.reg_values.insert(reg.name.clone(), reg.reset);
        }
        self.timers.reset(self.elapsed_us);
        self.dr_state.fill(DataReadyState::Idle);
        self.dr_reads.fill(0);
        self.it_state.fill(DataReadyState::Idle);
        if let Some(m) = self.rules.as_mut() {
            m.reset();
            m.set_time_us(self.elapsed_us);
        }
        self.write_buf.clear();
        (self.pointer, self.latched, self.read_idx) = (None, false, 0);
        self.refresh_field_driven_periods();
        true
    }

    fn commit_register_write(&mut self, reg: &I2cRegister, written: u32) {
        let name = reg.name.clone();
        if self.maybe_soft_reset(&name, written) {
            return;
        }
        let prev = self.reg_values.get(&name).copied().unwrap_or(0);
        let stored = if write_is_translated(reg) {
            self.commit_translated_write(reg, written)
        } else {
            apply_write(reg, prev, written)
        };
        self.reg_values.insert(name.clone(), stored);
        if !self.timers.is_empty() {
            self.timers.start_on_write(&name, stored, self.elapsed_us);
            self.refresh_field_driven_periods();
        }
        if !self.data_ready.is_empty() {
            // Acknowledge first, then start: a part whose start and clear
            // registers are the same would otherwise clear the conversion it
            // just started.
            self.clear_on_write(&name);
            self.start_conversions(&name, stored);
        }
        self.raise_and_settle(
            Event::Write {
                register: name,
                field: None,
            },
            i64::from(written),
        );
    }

    fn commit_short_msb_write(&mut self) {
        if !self.update_msb_on_short_write || self.command_mode || self.reg_pointerless {
            return;
        }
        let pointer_bytes = usize::from(self.pointer_width);
        if self.write_buf.len() != pointer_bytes + 1 {
            return;
        }
        let Some(pointer) = self.pointer else { return };
        let Some(reg) = self
            .find_register(pointer)
            .filter(|reg| reg.access == I2cAccess::Rw && reg.width > 1 && reg.endian == Endian::Be)
            .cloned()
        else {
            return;
        };
        let shift = u32::from(reg.width - 1) * 8;
        if shift >= u32::BITS {
            return;
        }
        let byte_mask = 0xFFu32 << shift;
        let mut partial_reg = reg.clone();
        partial_reg.write_mask = Some(reg.write_mask.unwrap_or(u32::MAX) & byte_mask);
        let written = u32::from(self.write_buf[pointer_bytes]) << shift;
        self.commit_register_write(&partial_reg, written);
    }

    /// The wire write itself, split out so the framing counter above can store
    /// the byte and then raise `frame` without holding a borrow.
    fn write_inner(&mut self, data: u8) {
        // Register-file mode (byte-addressable): first post-START byte selects
        // the pointer; subsequent bytes are data, and the pointer auto-increments
        // when its enable field is set. The enable is checked LIVE (after the
        // store) so the write that sets the field also advances the pointer.
        if let Some(regs) = self.file.as_mut() {
            let pointer_bytes = u32::from(self.pointer_width);
            if self.file_first_write_sets_pointer && self.file_writes_since_frame < pointer_bytes {
                // Address bytes arrive HIGH byte first — the order every
                // 16-bit-addressed I²C part uses, and a no-op for a 1-byte
                // pointer, which still lands `data & mask` exactly as before.
                let acc = if self.file_writes_since_frame == 0 {
                    u16::from(data)
                } else {
                    (self.file_pointer << 8) | u16::from(data)
                };
                self.file_pointer = acc & self.file_pointer_mask;
            } else if !regs.is_empty() {
                let idx = self.file_pointer as usize % regs.len();
                regs[idx] = data;
                if self.pca9685_led_output.is_some() {
                    if (0xfa..=0xfd).contains(&idx) {
                        self.pca9685_global_output_unknown = true;
                    }
                    if idx == 0xfe {
                        self.pca9685_prescale_unknown = regs[0] & 0x10 == 0 || data < 3;
                    }
                    if idx == 0 && data & 0x40 != 0 {
                        self.pca9685_external_clock_unknown = true;
                    }
                }
                // OCH=1 commits a channel only after all four PWM bytes
                // have been written, on the final acknowledged byte.
                if (0x06..0x46).contains(&idx) && regs.get(1).is_some_and(|mode2| mode2 & 0x08 != 0)
                {
                    if let Some(output) = self.pca9685_led_output.as_mut() {
                        let offset = idx - 0x06;
                        let channel = offset / 4;
                        self.pca9685_ack_written[channel] |= 1 << (offset % 4);
                        if self.pca9685_ack_written[channel] == 0x0f {
                            let base = channel * 4;
                            output[base..base + 4].copy_from_slice(&regs[0x06 + base..0x0a + base]);
                            self.pca9685_ack_written[channel] = 0;
                        }
                    }
                }
                if Self::file_ai_enabled(&self.file_auto_increment, regs) {
                    self.file_pointer =
                        Self::next_write_pointer(self.file_pointer, self.write_page);
                }
            }
            self.file_writes_since_frame = self.file_writes_since_frame.saturating_add(1);
            return;
        }
        if !self.stream_responses.is_empty() {
            self.write_buf.push(data);
            if let Some(matched) = self
                .stream_responses
                .iter()
                .find(|rule| self.write_buf.ends_with(&rule.match_bytes))
            {
                self.read_buf = matched.reply.clone();
                self.read_idx = 0;
                self.write_buf.clear();
            } else if self.stream_max_pattern_len > 0
                && self.write_buf.len() > self.stream_max_pattern_len
            {
                let excess = self.write_buf.len() - self.stream_max_pattern_len;
                self.write_buf.drain(..excess);
            }
            return;
        }
        self.write_buf.push(data);
        if self.command_mode {
            // A command completes once `code_width` bytes have arrived (a
            // 16-bit big-endian Sensirion opcode, or a single-byte BH1750-style
            // opcode). Parameter words follow but are accepted and ignored
            // (params_words); write_buf keeps growing so this never re-fires.
            if self.write_buf.len() == self.code_width {
                let code = self.write_buf[..self.code_width]
                    .iter()
                    .fold(0u16, |acc, &b| (acc << 8) | b as u16);
                self.dispatch_command(code);
            } else if self.write_buf.len() == self.code_width + 2 {
                // The parameter word follows the opcode as one big-endian
                // 16-bit value, the same word order the opcode uses. Latch it
                // into the declared state variables and disarm, so a longer
                // write tail cannot re-apply it.
                if let Some(sets) = self.pending_state_param.take() {
                    let value = self.write_buf[self.code_width..]
                        .iter()
                        .fold(0u16, |acc, &b| (acc << 8) | u16::from(b));
                    for set in sets {
                        let value = match set.mask {
                            Some(mask) => value & mask,
                            None => value,
                        };
                        self.state.insert(set.name, value);
                    }
                }
            }
            return;
        }
        // Pointerless (PCF8574-shaped): there is no address byte at all. Every
        // byte is data for the single register at 0, and a multi-byte write is
        // a sequence of updates to it — which is exactly what an expander does
        // when firmware streams port values without re-addressing. This is the
        // `pointer_width: 0` end of the same axis `pointer_width: 2` is at.
        if self.reg_pointerless {
            let word = *self.write_buf.last().unwrap_or(&data);
            self.write_buf.clear();
            self.write_pointerless(word);
            return;
        }
        // Register mode: the first `pointer_width` bytes are the pointer
        // (big-endian, masked); the rest are a data write into the pointed rw
        // register. With the default width of 1 this is byte-for-byte the
        // single-pointer-byte path every device has always taken.
        let pointer_bytes = usize::from(self.pointer_width);
        if self.write_buf.len() <= pointer_bytes {
            if self.write_buf.len() == pointer_bytes {
                let acc = self.write_buf[..pointer_bytes]
                    .iter()
                    .fold(0u16, |a, &b| (a << 8) | u16::from(b));
                self.pointer = Some(acc & self.reg_pointer_mask);
                // The latched image belongs to the register we pointed at when
                // the read started. A master that writes a new pointer and then
                // reads — without a START between them — must see THAT register.
                // AVR TWI never calls `start()`, and classic ESP32's second
                // Wire transaction can reach `read()` with the previous word
                // still latched; leaving it served `0xFF` past the old buffer
                // (Arduino matrix L3: config `0x399F`, bus `0xFFFF`).
                self.latched = false;
                self.read_idx = 0;
            }
            return;
        }
        let Some(ptr) = self.pointer else { return };
        // Byte-wise auto-increment applies to WRITES as well as reads: the
        // pointer IS the cursor, so a block write streams consecutive registers
        // in one transaction. ST's VL53L0X API writes the 6-byte reference-SPAD
        // enable map that way (`VL53L0X_WriteMulti` at 0xB0) and then reads it
        // back and compares, so a model that only accepted a write whose length
        // exactly matched one register's width would fail that comparison.
        if self.reg_auto_increment {
            self.pointer = Some(self.next_pointer(ptr));
            self.write_byte_at(ptr, data);
            return;
        }
        let Some(reg) = self.find_register(ptr) else {
            return;
        };
        if reg.access != I2cAccess::Rw || self.write_buf.len() != pointer_bytes + reg.width as usize
        {
            return;
        }
        let reg = reg.clone();
        let written = unpack(&self.write_buf[pointer_bytes..], reg.endian);
        self.commit_register_write(&reg, written);
    }
}

impl I2cDevice for GenericI2cDevice {
    /// Exact built-in PCA9685 output latch:
    /// `((OFF - ON) mod 4096)` counts of a `4096 * (PRE_SCALE + 1) / 25 MHz`
    /// frame (datasheet Rev. 4 §7.3.1). `None` covers sleep, static levels,
    /// and unsupported output configurations. `None` also covers
    /// unknown output, so callers must not interpret it as evidence of silence.
    fn pwm_channel_pulse_us(&self, channel: u8) -> Option<f64> {
        if channel >= 16
            || self.pca9685_global_output_unknown
            || self.pca9685_external_clock_unknown
            || self.pca9685_prescale_unknown
        {
            return None;
        }
        let file = self.file.as_ref()?;
        // Open-drain has no modeled pull-up; INVRT is not modeled.
        let mode2 = *file.get(1)?;
        if file.first()? & 0x50 != 0 || mode2 & 0x10 != 0 || mode2 & 0x04 == 0 {
            return None;
        }
        let frame_us = 4096.0 * (f64::from(*file.get(0xFE)?) + 1.0) / 25.0;
        // This latch is populated only for the exact built-in PCA descriptor.
        let output = self.pca9685_led_output.as_ref()?;
        let i = usize::from(channel) * 4;
        let (on_l, on_h, off_l, off_h) = (output[i], output[i + 1], output[i + 2], output[i + 3]);
        if off_h & 0x10 != 0 {
            return None;
        }
        if on_h & 0x10 != 0 {
            return None; // FULL_ON is a static level, not a pulse.
        }
        let on = u32::from(on_l) | (u32::from(on_h & 0x0F) << 8);
        let off = u32::from(off_l) | (u32::from(off_h & 0x0F) << 8);
        if on == off {
            return None;
        }
        let counts = (off + 4096 - on) % 4096;
        Some(f64::from(counts) / 4096.0 * frame_us)
    }

    fn artifacts(
        &self,
        id: &str,
        _: &crate::inspect::InspectOpts,
    ) -> Vec<crate::inspect::Artifact> {
        if !self.stream_responses.is_empty() {
            return Vec::new();
        }
        let registers: std::collections::BTreeMap<_, _> = self
            .registers
            .iter()
            .map(|r| (r.name.as_str(), self.register_word(&r.name)))
            .collect();
        let inputs: std::collections::BTreeMap<_, _> = self
            .channels
            .iter()
            .map(|channel| (channel.key.as_ref(), self.input_value(&channel.key)))
            .collect();

        // Register-file parts (PCA9685) have no named `registers:` map — the
        // live evidence is the byte image + derived observables. Without them
        // in meta, PRE_SCALE / LEDn_OFF / servo_angle never reach the inspect
        // wall or the prove oracle.
        let mut meta = serde_json::json!({"registers": registers, "inputs": inputs});
        if let Some(file) = self.file.as_ref() {
            // Sparse byte image — only non-zero offsets — so inspect stays
            // small while PRE_SCALE / LEDn_* still show up by address.
            let file_obj = serde_json::Map::from_iter(
                file.iter()
                    .enumerate()
                    .filter(|(_, b)| **b != 0)
                    .map(|(off, b)| (format!("{off}"), serde_json::json!(*b))),
            );
            meta["file"] = serde_json::Value::Object(file_obj);

            // PCA9685-shaped parts declare a `servo_angle` observable over the
            // LEDn block. Only then do we publish PRE_SCALE-derived period and
            // per-channel OFF counts — other register-file devices must not
            // inherit a PWM layout they do not have.
            let is_pca_pwm = self.observables.iter().any(|o| o.name == "servo_angle");
            if is_pca_pwm {
                // PRE_SCALE @ 0xFE: update period from the internal 25 MHz
                // oscillator (datasheet Rev. 4 §7.3.1):
                //   period_ms = 4096 * (prescale + 1) / 25e3
                if let Some(&prescale) = file.get(0xFE) {
                    let period_ms = 4096.0_f64 * (f64::from(prescale) + 1.0) / 25_000.0;
                    meta["pwm_period_ms"] = serde_json::json!(period_ms);
                    meta["prescale"] = serde_json::json!(prescale);
                }

                let mut off_counts = serde_json::Map::new();
                for ch in 0u8..16 {
                    let base = 0x06u16 + u16::from(ch) * 4;
                    let lo = file.get((base as usize) + 2).copied();
                    let hi = file.get((base as usize) + 3).copied();
                    if let (Some(lo), Some(hi)) = (lo, hi) {
                        let off = u16::from(lo) | (u16::from(hi & 0x0F) << 8);
                        off_counts.insert(format!("{ch}"), serde_json::json!(off));
                    }
                }
                if !off_counts.is_empty() {
                    meta["off_counts"] = serde_json::Value::Object(off_counts);
                }
                // The raw count alone is not an enabled PWM waveform:
                // MODE1.SLEEP and LEDn_OFF_H FULL_OFF must be observable.
                meta["mode1_sleep"] =
                    serde_json::json!(file.first().is_some_and(|value| value & 0x10 != 0));
                let mut full_off = serde_json::Map::new();
                for ch in 0u8..16 {
                    let hi = 0x09usize + usize::from(ch) * 4;
                    if let Some(&value) = file.get(hi) {
                        full_off.insert(ch.to_string(), serde_json::json!(value & 0x10 != 0));
                    }
                }
                meta["full_off"] = serde_json::Value::Object(full_off);
            }

            let mut observables = serde_json::Map::new();
            for obs in &self.observables {
                let mut channels = serde_json::Map::new();
                for ch in 0..obs.channels {
                    if let Some(v) = self.observable(&obs.name, ch) {
                        channels.insert(format!("{ch}"), serde_json::json!(v));
                    }
                }
                observables.insert(obs.name.clone(), serde_json::Value::Object(channels));
            }
            if !observables.is_empty() {
                meta["observables"] = serde_json::Value::Object(observables);
            }
        }

        vec![crate::inspect::Artifact {
            kind: "i2c_registers".into(),
            id: id.into(),
            meta,
            bytes: None,
        }]
    }
    fn address(&self) -> u8 {
        self.address
    }

    fn start(&mut self) {
        // (Re)START frames a new phase within the transaction: rewind the read
        // cursor and clear the register latch and the write accumulator. The
        // pointer (register mode) and any pending delayed response survive.
        self.commit_short_msb_write();
        // A bare command word latches its `absent` state as soon as the master
        // moves on, which can happen at a repeated START inside the same
        // transaction (SPS30: `0x0010` alone means start/float, and the very
        // next read must already see float). `stop()` covers the ordinary case;
        // this covers the repeated-START one.
        self.absorb_absent_state_param();
        self.write_buf.clear();
        if self.stream_responses.is_empty() {
            self.read_idx = 0;
        }
        self.latched = false;
        // A new read phase is a new observation in auto-increment mode.
        self.observed = None;
        // Register-file mode: the first write after START selects the pointer,
        // exactly like the hand-written PCA9685 (which resets its write counter
        // on START only).
        self.file_writes_since_frame = 0;
        if self.reg_pointerless {
            self.pointer = Some(0);
        }
        self.raise_and_settle(Event::Start, 0);
    }

    fn stop(&mut self) {
        // STOP commits staged output only in OCH=0. OCH=1 waits for
        // all four bytes of each channel, including across repeated STARTs.
        if let (Some(output), Some(file)) = (&mut self.pca9685_led_output, &self.file) {
            if file.get(1).is_some_and(|mode2| mode2 & 0x08 == 0) {
                if let Some(leds) = file.get(0x06..0x46) {
                    output.copy_from_slice(leds);
                    self.pca9685_ack_written = [0; 16];
                }
            }
        }
        // End of transaction: clear the write accumulator so the next command /
        // pointer starts fresh (the C3 controller only calls start() on a
        // repeated START, so the real reset happens here — same as veml7700 /
        // scd41). The read latch is the same kind of transaction state: the
        // next read, even with no new START, must sample the pointer again
        // rather than continue off the end of the word just clocked out.
        self.commit_short_msb_write();
        self.absorb_absent_state_param();
        self.latched = false;
        self.file_writes_since_frame = 0;
        if self.stream_responses.is_empty() {
            self.write_buf.clear();
            self.read_idx = 0;
        }
        self.raise_and_settle(Event::Stop, 0);
        // A transaction boundary always closes a frame, so a SHORT message is
        // delivered rather than silently swallowed (see `FrameSpec`) — the
        // shape a command shell needs, where a truncated command must be seen
        // and rejected rather than waited on forever.
        if self.frames.is_some() {
            self.frame_bytes = 0;
            // A frame the LENGTH already closed leaves nothing new on the wire,
            // so this boundary frame carries no bytes rather than re-serving a
            // message the rules have already handled.
            if self.frame_closed {
                self.frame_buf.clear();
                self.frame_closed = false;
            }
            // Same contract as the SPI twin: see `FrameSpec::discard_partial`.
            if self.frames.as_ref().is_some_and(|f| f.discard_partial) {
                self.frame_buf.clear();
            } else {
                self.close_frame(0);
            }
        }
    }

    fn write(&mut self, data: u8) {
        // Framing, if the part declares any: count the bytes the master put on
        // the wire and close the frame the moment the declared length is
        // reached, WITHOUT waiting for a STOP. A fixed-length command shell is
        // expected to act on the last byte of the command, not on the end of
        // the transaction — a master that streams two commands in one
        // transaction must get two frames.
        if self.frames.is_some() {
            if self.frame_closed {
                self.frame_buf.clear();
                self.frame_closed = false;
            }
            self.frame_buf.push(data);
        }
        if let Some(length) = self.frames.as_ref().and_then(|f| f.length) {
            if length > 0 {
                self.frame_bytes = self.frame_bytes.saturating_add(1);
                if self.frame_bytes >= length {
                    self.frame_bytes = 0;
                    // The byte itself is stored below FIRST; the frame event is
                    // raised after, so a rule sees the complete message. The
                    // borrow is released by the time `raise` runs.
                    self.write_inner(data);
                    self.close_frame(i64::from(data));
                    return;
                }
            }
        }
        self.write_inner(data);
    }

    fn read(&mut self) -> u8 {
        if !self.stream_responses.is_empty() {
            return if self.read_idx < self.read_buf.len() {
                let b = self.read_buf[self.read_idx];
                self.read_idx += 1;
                b
            } else {
                self.stream_idle_byte
            };
        }
        // Register-file mode: return the pointed byte and auto-increment (live).
        if let Some(regs) = self.file.as_ref() {
            if regs.is_empty() {
                return 0;
            }
            let idx = self.file_pointer as usize % regs.len();
            let v = regs[idx];
            if Self::file_ai_enabled(&self.file_auto_increment, regs) {
                // Sequential READ rolls over the whole array — `write_page`
                // wraps writes only, which is what the EEPROM datasheets say.
                self.file_pointer = self.file_pointer.wrapping_add(1);
            }
            return v;
        }
        if self.command_mode {
            // Readiness is decided at the first byte of a read phase. The
            // part NACKs a read header before its response is ready, so a
            // phase that starts early carries no data even if the response
            // becomes ready while its bytes are clocked.
            if self.read_idx == 0 && self.pending.is_some() && self.elapsed_us >= self.ready_at_us {
                self.read_buf = self.pending.take().unwrap();
                self.read_idx = 0;
            }
            // Continuous mode: the first byte of a read phase samples afresh.
            if self.read_idx == 0 && self.pending.is_none() {
                if let Some(code) = self.continuous_cmd {
                    if let Some(cmd) = self.find_command(code).cloned() {
                        if let Ok(slots) = self.observed_slots() {
                            self.read_buf = self.build_response(&cmd, code, &slots);
                        }
                    }
                }
            }
            // `not_ready_byte` — the byte the part answers while a delayed
            // response is still cooking. Absent ⇒ 0xFF (open bus), which is what
            // every descriptor written before the key answered. See
            // `I2cSpec::not_ready_byte`.
            let idle = if self.response_failed {
                self.reg_unmapped_byte
            } else if self.pending.is_some() {
                self.not_ready_byte
            } else {
                0xFF
            };
            let byte = self.read_buf.get(self.read_idx).copied().unwrap_or(idle);
            self.read_idx += 1;
            return byte;
        }
        // Register mode with byte-wise auto-increment: every read drives the
        // byte at the pointer and walks it, so a master can pull a contiguous
        // block in one transaction. No latch — the pointer IS the cursor.
        if self.reg_auto_increment {
            if !self.data_ready.is_empty() {
                self.tick_data_ready();
            }
            if !self.indexed_tables.is_empty() {
                self.tick_indexed_tables();
            }
            let addr = self.pointer.unwrap_or(0);
            // One observation per register word: the noise-applied slot view is
            // sampled when a word starts and held until its last byte is out.
            if self.observed.is_none() {
                self.observed = Some(self.observed_slots());
            }
            let (byte, hit) = match self.observed.as_ref() {
                Some(Ok(observed)) => self.byte_at(addr, observed),
                Some(Err(_)) => {
                    // Hold a failed observation for the same word as a good one.
                    let done = self.register_covering(addr).is_none_or(|reg| {
                        usize::from(addr - reg.addr) + 1 == usize::from(reg.width)
                    });
                    self.pointer = Some(self.next_pointer(addr));
                    if done {
                        self.observed = None;
                    }
                    return self.reg_unmapped_byte;
                }
                None => unreachable!("observed was just populated"),
            };
            self.pointer = Some(self.next_pointer(addr));
            // Clear only once the whole word has been delivered: clearing on the
            // first byte of a 2-byte result would drop the flag while the master
            // is still mid-read. Same reason the self-driving updates fire here
            // and are keyed on the register's START address, which is what
            // `apply_read_complete_updates` matches a trigger against.
            if let Some((name, start)) = hit {
                // The FIFO entry pops when the LAST byte of the register
                // carrying `pop: true` has been clocked out. A driver that
                // abandons the burst earlier gets the same sample again, which
                // is what the silicon does with a read that never completed.
                self.fifo_pop_after_read(&name);
                if !self.data_ready.is_empty() {
                    self.clear_on_read(&name);
                }
                // `on_read: clear` — the word has been delivered in full, so
                // the read has COMPLETED (see `RegisterSpec::on_read`).
                if self.find_register(start).is_some_and(read_clears) {
                    self.reg_values.insert(name.clone(), 0);
                }
                if !self.updates.is_empty() {
                    self.apply_read_complete_updates(start);
                }
                // Word complete: the next word is a new observation.
                self.observed = None;
                // Tier 2: the read event fires once the WHOLE word is out, for
                // the same reason `clear_on_read` does — a rule that drops an
                // interrupt line must not drop it mid-word.
                self.raise_and_settle(Event::Read { register: name }, 0);
            }
            return byte;
        }
        // Register mode: latch the pointed register's bytes on the first read.
        if !self.latched {
            self.response_failed = false;
            // Any conversion whose deadline has passed becomes readable here —
            // the only point at which the status bit is observable.
            if !self.data_ready.is_empty() {
                self.tick_data_ready();
            }
            if !self.indexed_tables.is_empty() {
                self.tick_indexed_tables();
            }
            let slots = match self.observed_slots() {
                Ok(slots) => slots,
                Err(_) => {
                    self.response_failed = true;
                    let width = self
                        .pointer
                        .and_then(|p| self.find_register(p))
                        .map_or(1, |reg| usize::from(reg.width));
                    self.read_buf = vec![self.reg_unmapped_byte; width];
                    self.read_idx = 1;
                    self.latched = !self.reg_pointerless;
                    return self.reg_unmapped_byte;
                }
            };
            let (bytes, name) = match self.pointer.and_then(|p| self.find_register(p)) {
                Some(reg) => {
                    // A `fifo:` register serves the queue's OLDEST entry while
                    // the queue is non-empty, and falls through to its live
                    // `source:` when it is empty — which is exactly what
                    // bypass mode is, with no second mode flag to keep in step.
                    let raw = match self.fifo_word(reg) {
                        Some(word) => pack(word as u32, reg.width, reg.endian),
                        None => register_read_bytes(reg, &slots, &self.reg_values),
                    };
                    // Status bits are OR'd over whatever the register stores, so
                    // one register carries the firmware-written enable bits and
                    // the model-driven ready flags at once.
                    let overlay = self.ready_overlay(&reg.name);
                    let bytes = if overlay == 0 {
                        raw
                    } else {
                        pack(unpack(&raw, reg.endian) | overlay, reg.width, reg.endian)
                    };
                    (bytes, Some(reg.name.clone()))
                }
                // Unknown pointer reads a zero word, matching veml7700.
                None => (vec![0, 0], None),
            };
            let clears_on_read = self
                .pointer
                .and_then(|p| self.find_register(p))
                .is_some_and(read_clears);
            self.read_buf = bytes;
            // The datasheets clear the flag on a read of the result register
            // ("reset when one of the corresponding result registers is read"),
            // so it happens as the read latches, not after the last byte.
            if let Some(name) = name {
                if !self.data_ready.is_empty() {
                    self.clear_on_read(&name);
                }
                // `on_read: clear` acts at the SAME moment, for the same
                // datasheet reason ("reset when the corresponding result
                // register is read") — the master keeps the bytes already
                // latched above. See `RegisterSpec::on_read`.
                if clears_on_read {
                    self.reg_values.insert(name.clone(), 0);
                }
                // Tier 2 LAST, so a rule sees the register AFTER both built-in
                // clears — the post-side-effect contract the rule machine
                // documents.
                self.raise_and_settle(Event::Read { register: name }, 0);
            }
            self.latched = true;
        }
        let fallback = if self.response_failed {
            self.reg_unmapped_byte
        } else {
            0xFF
        };
        let byte = self
            .read_buf
            .get(self.read_idx)
            .copied()
            .unwrap_or(fallback);
        self.read_idx += 1;
        // Pointerless part: there is nothing to walk past. The datasheet's
        // "reading from the port" says every byte the master clocks is a fresh
        // read of the port, so re-arm the latch instead of running off the end
        // of a one-byte register and returning open-bus 0xFF.
        if self.reg_pointerless {
            self.latched = false;
            self.read_idx = 0;
        }
        // A failed observation did not deliver a measurement: it must not
        // advance self-driving inputs or consume a FIFO entry.
        if self.response_failed {
            return byte;
        }
        // Self-driving updates: fire when the full multi-byte word has just been
        // consumed (e.g. the TMP102 +0.5 °C drift after each temperature read).
        if !self.updates.is_empty() {
            if let Some(ptr) = self.pointer {
                if let Some(width) = self.find_register(ptr).map(|r| r.width as usize) {
                    if self.read_idx == width {
                        self.apply_read_complete_updates(ptr);
                    }
                }
            }
        }
        // A FIFO entry pops when the LAST byte of the register that carries
        // `pop: true` has been clocked out. A driver that abandons the burst
        // after an earlier axis gets the same sample again next time, which is
        // what the silicon does with a read that never completed.
        if let Some(ptr) = self.pointer {
            if let Some((name, width)) = self
                .find_register(ptr)
                .filter(|r| r.fifo.as_ref().is_some_and(|f| f.pop))
                .map(|r| (r.name.clone(), r.width as usize))
            {
                if self.read_idx == width {
                    self.fifo_pop_after_read(&name);
                }
            }
        }
        byte
    }

    fn advance_time_us(&mut self, us: u64) {
        // A non-zero advance is the proof that this bus has an honest µs source
        // and that `data_ready` gating is meaningful here. Zero-length slices
        // (the central drive runs every slice) prove nothing either way.
        if us > 0 {
            self.time_source_seen = true;
        }
        let target_us = self.elapsed_us.saturating_add(us);
        // Step chronologically across subscribed data-ready completions and due timers.
        let mut fired = 0u32;
        loop {
            let next_dr = self
                .dr_state
                .iter()
                .enumerate()
                .filter_map(|(i, s)| match *s {
                    DataReadyState::Converting(d)
                        if self.dr_event_subscribed[i] && d <= target_us =>
                    {
                        Some((d, i))
                    }
                    _ => None,
                })
                .min();
            let next_timer = self.timers.next_deadline_at_or_before(target_us);
            match (next_dr, next_timer) {
                (Some((dl, i)), t) if t.is_none_or(|tdl| dl <= tdl) => {
                    self.elapsed_us = dl;
                    self.set_rule_time_us(dl);
                    self.dr_state[i] = DataReadyState::Ready;
                    let name = self.data_ready[i].name.clone();
                    self.raise_and_settle(Event::DataReady { name }, 0);
                }
                (_, Some(_)) => {
                    let Some((dl, name, actions)) = self.timers.pop_next_due(target_us) else {
                        break;
                    };
                    self.elapsed_us = dl;
                    self.set_rule_time_us(dl);
                    actions
                        .iter()
                        .for_each(|a| apply_timing_action(a, &mut self.reg_values));
                    self.fill_fifos_on_timer(&name);
                    self.raise_and_settle(Event::Timer { name }, 0);
                }
                _ => break,
            }
            fired += 1;
            if fired >= 4096 {
                self.timers.reanchor_overdue(target_us);
                for (i, s) in self.dr_state.iter_mut().enumerate() {
                    if self.dr_event_subscribed[i]
                        && matches!(*s, DataReadyState::Converting(d) if d <= target_us)
                    {
                        *s = DataReadyState::Ready;
                    }
                }
                break;
            }
        }
        self.elapsed_us = target_us;
        self.set_rule_time_us(target_us);
    }

    /// Tier 2: hand the bus whatever pin transitions the rules queued. Empty
    /// for every part that declares no `outputs:`.
    fn take_pin_drives(&mut self) -> Vec<(String, bool)> {
        match self.rules.as_mut() {
            Some(m) => m.take_pin_drives(),
            None => Vec::new(),
        }
    }

    fn as_any(&self) -> Option<&dyn std::any::Any> {
        Some(self)
    }
    fn as_any_mut(&mut self) -> Option<&mut dyn std::any::Any> {
        Some(self)
    }
    fn as_sim_input_mut(&mut self) -> Option<&mut dyn SimInput> {
        Some(self)
    }
}

impl SimInput for GenericI2cDevice {
    fn input_channels(&self) -> &[InputChannel] {
        &self.channels
    }

    fn validate_atomic_inputs(
        &self,
        sets: &[(&str, f64)],
    ) -> Result<(), crate::sim_input::SimInputError> {
        let exact = self.derived.iter().any(CompiledDerived::is_exact);
        if exact && self.rules.is_some() {
            return Err(crate::sim_input::SimInputError::Evaluation(
                "atomic inputs with exact derived expressions and input rules are unsupported"
                    .to_owned(),
            ));
        }
        let mut prospective = self.slots.clone();
        for &(key, value) in sets {
            self.require_channel(key, value)?;
            prospective.insert(key.to_owned(), value);
            if exact {
                // Match each individual set_input's prospective prefix, not
                // just the final batch. Evaluation must not consume noise or
                // leak computed slots into the next prefix.
                let mut checked = prospective.clone();
                eval_derived(&self.derived, &mut checked).map_err(|error| {
                    crate::sim_input::SimInputError::Evaluation(format!("input '{key}': {error:#}"))
                })?;
            }
        }
        Ok(())
    }

    fn set_input(&mut self, key: &str, value: f64) -> Result<(), SimInputError> {
        self.require_channel(key, value)?;
        if self.derived.iter().any(CompiledDerived::is_exact) {
            // Validate the deterministic prospective view without consuming noise.
            let mut prospective = self.slots.clone();
            prospective.insert(key.to_string(), value);
            eval_derived(&self.derived, &mut prospective).map_err(|error| {
                crate::sim_input::SimInputError::Evaluation(format!("input '{key}': {error:#}"))
            })?;
        }
        self.slots.insert(key.to_string(), value);
        self.raise_and_settle(
            Event::Input {
                key: key.to_string(),
            },
            0,
        );
        Ok(())
    }

    fn component_id(&self) -> Option<&str> {
        self.component_id.as_deref()
    }

    fn set_component_id(&mut self, id: String) {
        self.component_id = Some(id.clone());
        // Re-key the noise states so two identical devices on one bus diverge.
        for (key, n) in self.noise.iter_mut() {
            *n = ChannelNoise::new(0, &id, key, n.sigma(), n.bias(), n.tau_s());
        }
    }
}

/// Validate the static descriptor contract for the `i2c_device` primitive.
///
/// Kept separate from construction so a manifest can preflight every carried
/// pack without leaking runtime channel tables for leaves it does not attach.
pub(crate) fn validate_descriptor(descriptor: &DeviceDescriptor) -> Result<()> {
    if descriptor.behavior.primitive != "i2c_device" {
        bail!(
            "declarative i2c kit requires behavior.primitive: i2c_device, got '{}'",
            descriptor.behavior.primitive
        );
    }
    let spec = descriptor
        .behavior
        .i2c
        .as_ref()
        .context("declarative i2c kit is missing behavior.i2c")?;
    anyhow::ensure!(
        spec.default_address <= 0x7f,
        "behavior.i2c.default_address must be a 7-bit I²C address"
    );
    validate_spec(spec)?;
    // A timer fires at registers BY NAME. A register-file device has no names,
    // so a timer there could never do anything; say so at load rather than
    // shipping a part whose clock is wired to nothing.
    let names: Vec<String> = spec.registers.iter().map(|r| r.name.clone()).collect();
    if !descriptor.behavior.timers.is_empty() && names.is_empty() {
        bail!(
            "behavior.timers needs a named register map: a timer fires at registers by name,              and this device declares commands or a register_file"
        );
    }
    validate_timers(
        &descriptor.behavior.timers,
        &names,
        &descriptor.behavior.rules,
    )?;
    // Derived channels are compiled here as well as at construction, so a
    // manifest preflight rejects a broken expression without building a device.
    let input_keys: Vec<String> = descriptor
        .metadata
        .as_ref()
        .map(|m| m.inputs.iter().map(|i| i.key.clone()).collect())
        .unwrap_or_default();
    let derived = compile_derived(&descriptor.behavior.derived, &input_keys)?;
    // A `source_from` table entry that names no channel would read 0.0 forever
    // on that mux setting — a converter silently reporting ground on one of its
    // inputs, which is exactly the kind of quiet wrong answer a twin exists to
    // refuse.
    for reg in spec.registers.iter().filter(|r| r.source_from.is_some()) {
        let sf = reg.source_from.as_ref().expect("filtered");
        for (value, key) in &sf.table {
            let known =
                input_keys.iter().any(|k| k == key) || derived.iter().any(|d| &d.name == key);
            if !known {
                bail!(
                    "register '{}' source_from maps field value {value} to '{key}', which is \
                     neither a declared input channel nor a derived channel",
                    reg.name
                );
            }
        }
    }
    // Tier 2: every expression must parse and every name a rule mentions must
    // be declared. Both are LOAD errors, so a typo in a generated part document
    // fails in manifest preflight rather than evaluating to a silent zero at
    // the first transaction (see `labwired_config::expr` on why evaluation is
    // deliberately total and validation deliberately is not).
    labwired_config::compile_rules(&descriptor.behavior.rules)
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    super::declarative_gpio::validate_rule_names(descriptor)?;
    if let Some(sr) = &spec.soft_reset {
        anyhow::ensure!(
            spec.registers.iter().any(|r| r.name == sr.register),
            "device '{}': i2c.soft_reset names undeclared register '{}'",
            descriptor.r#type,
            sr.register
        );
    }
    for rule in &descriptor.behavior.rules {
        if let Event::DataReady { name } = &rule.on {
            if !descriptor.behavior.timers.is_empty() {
                bail!("data-ready events cannot yet be combined with device timers");
            }
            if spec
                .data_ready
                .iter()
                .filter(|ready| &ready.name == name)
                .count()
                != 1
            {
                bail!(
                    "data-ready event '{}' must name exactly one conversion",
                    name
                );
            }
            if spec
                .data_ready
                .iter()
                .any(|ready| &ready.name == name && ready.conversion_us == 0)
            {
                bail!(
                    "data-ready event '{}' cannot subscribe to a zero-duration conversion",
                    name
                );
            }
        }
    }
    // Rule actions write register storage directly, without the I2C write
    // path's conversion start/cancellation side effects. Refuse this ambiguous
    // combination rather than let a subscribed conversion outlive a rule that
    // disables it. Unsubscribed, read-driven descriptors retain their behavior.
    for ready in &spec.data_ready {
        let subscribed = descriptor
            .behavior
            .rules
            .iter()
            .any(|rule| matches!(&rule.on, Event::DataReady { name } if name == &ready.name));
        if !subscribed {
            continue;
        }
        let start = spec
            .registers
            .iter()
            .find(|reg| reg.name == ready.start_register)
            .expect("validated data-ready start register");
        if read_clears(start) {
            bail!(
                "subscribed data-ready start register '{}' cannot clear on read",
                start.name
            );
        }
        for update in &spec.updates {
            let trigger = &update.trigger.read_complete;
            if trigger.register.as_deref() == Some(start.name.as_str())
                || trigger.pointer == Some(start.addr)
            {
                bail!(
                    "read-complete update cannot modify subscribed data-ready start register '{}'",
                    start.name
                );
            }
        }
        for table in &spec.indexed_tables {
            if table.data_register == ready.start_register {
                bail!(
                    "indexed table '{}' cannot write subscribed data-ready start register '{}'",
                    table.name,
                    ready.start_register
                );
            }
        }
        // A self-clearing GO bit is different: it clears after the part has
        // acted on the master's start write and is not a cancellation request.
        // Preserve that established on-demand behavior.
        // FIFO count/watermark reflection also mutates raw register storage
        // without invoking the conversion lifecycle, including on a FIFO read.
        for fifo in &descriptor.behavior.fifos {
            let count_targets_start = fifo
                .count
                .as_ref()
                .is_some_and(|count| count.register == ready.start_register);
            let watermark_targets_start = fifo
                .watermark
                .as_ref()
                .is_some_and(|watermark| watermark.set.register == ready.start_register);
            if count_targets_start || watermark_targets_start {
                bail!(
                    "FIFO '{}' cannot reflect into start register '{}' of subscribed data-ready conversion '{}'",
                    fifo.name,
                    ready.start_register,
                    ready.name
                );
            }
        }
        for rule in &descriptor.behavior.rules {
            for action in &rule.actions {
                let register = match action {
                    labwired_config::Action::Set(bits) | labwired_config::Action::Clear(bits) => {
                        Some(&bits.register)
                    }
                    labwired_config::Action::Write { register, .. } => Some(register),
                    _ => None,
                };
                if register == Some(&ready.start_register) {
                    bail!(
                        "rule actions cannot modify start register '{}' of subscribed data-ready conversion '{}'",
                        ready.start_register,
                        ready.name
                    );
                }
            }
        }
    }
    Ok(())
}

/// Every response list a command can answer with: the unconditional `response:`
/// plus each `response_when:` branch. Load-time validation walks all of them, so
/// a branch cannot smuggle an unchecked word (odd width, oversized field, bad
/// float32) past the gates the unconditional list already passes.
fn command_response_lists(cmd: &I2cCommand) -> impl Iterator<Item = &[ResponseWord]> {
    std::iter::once(cmd.response.as_slice())
        .chain(cmd.response_when.iter().map(|b| b.response.as_slice()))
}

/// A descriptor is exactly one shape (registers XOR commands XOR register_file),
/// and command devices with CRC framing must use even-width words (CRC is
/// computed per 16-bit word).
fn validate_spec(spec: &I2cSpec) -> Result<()> {
    // Pointer width: 1 (the universal 8-bit pointer) or 2 (EEPROM-style 16-bit
    // addressing). Anything else is a typo that would quietly eat data bytes as
    // address bytes.
    if !(1..=2).contains(&spec.pointer_width) {
        bail!(
            "behavior.i2c pointer_width {} unsupported (1 or 2)",
            spec.pointer_width
        );
    }
    // A register whose pointer the device can never produce answers nothing.
    if spec.pointer_width == 1 {
        for reg in &spec.registers {
            if reg.addr > 0xFF {
                bail!(
                    "register '{}' addr {:#06x} needs pointer_width: 2 — a one-byte pointer                      can never select it",
                    reg.name,
                    reg.addr
                );
            }
        }
    }
    if let Some(page) = spec.write_page {
        if page < 2 {
            bail!("behavior.i2c write_page {page} is not a page (2 or more bytes)");
        }
        if spec.register_file.is_none() {
            bail!(
                "behavior.i2c declares write_page but no register_file (page wrap is a                  memory-array behaviour)"
            );
        }
    }
    let has_regs = !spec.registers.is_empty();
    let has_cmds = !spec.commands.is_empty();
    let has_file = spec.register_file.is_some();
    let has_stream = !spec.stream_responses.is_empty();
    match has_regs as u8 + has_cmds as u8 + has_file as u8 + has_stream as u8 {
        0 => bail!(
            "behavior.i2c declares none of registers / commands / register_file / stream_responses"
        ),
        1 => {}
        _ => bail!(
            "behavior.i2c declares more than one of registers / commands / register_file / \
             stream_responses (a device is exactly one shape)"
        ),
    }
    if spec.stream_idle_byte.is_some() && !has_stream {
        bail!("behavior.i2c declares stream_idle_byte without stream_responses");
    }
    for (idx, rule) in spec.stream_responses.iter().enumerate() {
        if rule.match_bytes.is_empty() {
            bail!("behavior.i2c.stream_responses[{idx}] has empty match_bytes");
        }
    }
    if spec.update_msb_on_short_write {
        if !has_regs || has_cmds || has_file || spec.pointer_bytes == 0 {
            bail!(
                "behavior.i2c update_msb_on_short_write requires a pointer-addressed register map"
            );
        }
        let wide_rw = spec
            .registers
            .iter()
            .filter(|r| r.access == I2cAccess::Rw && r.width > 1)
            .collect::<Vec<_>>();
        if wide_rw.is_empty()
            || wide_rw.iter().any(|r| {
                r.endian != Endian::Be
                    || r.calendar.is_some()
                    || r.encode.as_ref().is_some_and(|encode| encode.bcd)
            })
        {
            bail!(
                "behavior.i2c update_msb_on_short_write requires writable, multi-byte big-endian storage registers"
            );
        }
    }
    // `observables` read the byte register file; `updates` drive a wide register.
    if !spec.observables.is_empty() && !has_file {
        bail!("behavior.i2c declares observables but no register_file (observables read it)");
    }
    if !spec.updates.is_empty() && !has_regs {
        bail!("behavior.i2c declares updates but no registers (updates drive a wide register)");
    }
    // A data_ready rule that names a register the device does not have would
    // silently never fire — the exact failure mode (a ready bit that never
    // appears) that hangs firmware inside a vendor poll loop. Reject it here.
    if !spec.data_ready.is_empty() && !has_regs {
        bail!(
            "behavior.i2c declares data_ready but no registers (data_ready gates a register bit)"
        );
    }
    for dr in &spec.data_ready {
        for (role, name) in [
            ("start_register", &dr.start_register),
            ("ready_register", &dr.ready_register),
        ] {
            if !spec.registers.iter().any(|r| &r.name == name) {
                bail!(
                    "data_ready '{}' {role} '{name}' is not a declared register",
                    dr.name
                );
            }
        }
        if dr.clear_on_read_all.len() > 32
            || (!dr.clear_on_read_all.is_empty() && !dr.clear_on_read.is_empty())
        {
            bail!(
                "data_ready '{}' invalid all-result acknowledgement group",
                dr.name
            );
        }
        let mut group_registers = std::collections::HashSet::new();
        let mut group_ready_mask = dr.ready_mask;
        for result in &dr.clear_on_read_all {
            if !spec.registers.iter().any(|r| r.name == result.register)
                || !group_registers.insert(&result.register)
                || group_ready_mask & result.ready_mask != 0
            {
                bail!(
                    "data_ready '{}' invalid or duplicate all-result register/mask",
                    dr.name
                );
            }
            group_ready_mask |= result.ready_mask;
        }
        for name in &dr.clear_on_read {
            if !spec.registers.iter().any(|r| &r.name == name) {
                bail!(
                    "data_ready '{}' clear_on_read '{name}' is not a declared register",
                    dr.name
                );
            }
        }
        if let Some(period) = &dr.period {
            if !spec.registers.iter().any(|r| r.name == period.register) {
                bail!(
                    "data_ready '{}' period register '{}' is not a declared register",
                    dr.name,
                    period.register
                );
            }
        }
        for name in &dr.clear_on_write {
            let Some(reg) = spec.registers.iter().find(|r| &r.name == name) else {
                bail!(
                    "data_ready '{}' clear_on_write '{name}' is not a declared register",
                    dr.name
                );
            };
            // A read-only register can never be written, so the clear could
            // never fire and firmware would hang on a flag that stays set —
            // the same silent-stall class `data_ready` was built to expose.
            if reg.access != I2cAccess::Rw {
                bail!(
                    "data_ready '{}' clear_on_write '{name}' is read-only — firmware could \
                     never clear the flag",
                    dr.name
                );
            }
        }
        if dr.start_mask == 0 || dr.ready_mask == 0 {
            bail!(
                "data_ready '{}' has an empty start_mask or ready_mask (it could never fire)",
                dr.name
            );
        }
        if let Some(value) = dr.start_value {
            if value & !dr.start_mask != 0 {
                bail!(
                    "data_ready '{}' start_value {:#x} has bits outside start_mask {:#x} \
                     (it could never match)",
                    dr.name,
                    value,
                    dr.start_mask
                );
            }
        }
        // The start bits must survive a firmware write, or the conversion could
        // never be started; the ready bits must NOT, or firmware could forge
        // readiness. Both are `write_mask` questions on the named registers.
        let start_reg = spec
            .registers
            .iter()
            .find(|r| r.name == dr.start_register)
            .expect("checked above");
        if start_reg.access != labwired_config::RegisterAccess::Rw {
            bail!(
                "data_ready '{}' start_register '{}' is read-only — firmware could never \
                 start a conversion",
                dr.name,
                dr.start_register
            );
        }
        if let Some(mask) = start_reg.write_mask {
            if dr.start_mask & !mask != 0 {
                bail!(
                    "data_ready '{}' start_mask {:#x} includes bits '{}' write_mask {:#x} \
                     protects — firmware could never start a conversion",
                    dr.name,
                    dr.start_mask,
                    dr.start_register,
                    mask
                );
            }
        }
        // Conversion controls are stored as u32 register values. Validate
        // the width before deriving the mask, including the legacy path with
        // no all-result acknowledgement group.
        let start_width_mask = match start_reg.width {
            1..=3 => (1u32 << (8 * u32::from(start_reg.width))) - 1,
            4 => u32::MAX,
            width => bail!(
                "data_ready '{}' start_register '{}' has unsupported width {}; expected 1..=4 bytes",
                dr.name,
                dr.start_register,
                width
            ),
        };
        for result in &dr.clear_on_read_all {
            if result.enable_mask & !start_width_mask != 0
                || start_reg
                    .write_mask
                    .is_some_and(|mask| result.enable_mask & !mask != 0)
            {
                bail!(
                    "data_ready '{}' all-result enable mask is not writable",
                    dr.name
                );
            }
        }
        let ready_reg = spec
            .registers
            .iter()
            .find(|r| r.name == dr.ready_register)
            .expect("checked above");
        if ready_reg.width < 4 && group_ready_mask >> (8 * u32::from(ready_reg.width)) != 0 {
            bail!(
                "data_ready '{}' all-result status mask exceeds register width",
                dr.name
            );
        }
        let writable = match (ready_reg.access, ready_reg.write_mask) {
            (labwired_config::RegisterAccess::R, _) => 0,
            (labwired_config::RegisterAccess::Rw, Some(mask)) => mask,
            (labwired_config::RegisterAccess::Rw, None) => u32::MAX,
        };
        if group_ready_mask & writable != 0 {
            bail!(
                "data_ready '{}' ready_mask {:#x} overlaps bits firmware may write in '{}' — \
                 the status bit must be model-owned (narrow its write_mask)",
                dr.name,
                dr.ready_mask,
                dr.ready_register
            );
        }
    }
    // A bank-carrying register on a device with no bank select could never
    // decode; a bank select with no banked register is dead configuration.
    // Either way the descriptor means something it does not do, so reject it.
    if spec.page_register.is_none() && spec.registers.iter().any(|r| r.page.is_some()) {
        bail!("a register declares a `page` but the device declares no `page_register`");
    }
    if spec.page_register.is_some() && !spec.registers.iter().any(|r| r.page.is_some()) {
        bail!("`page_register` is declared but no register names a `page`");
    }
    // `source_from` is a mux over another register's bit-field: the register has
    // to exist, the mask has to select something, and a table that maps nothing
    // is a mux that never switches.
    for reg in spec.registers.iter().filter(|r| r.source_from.is_some()) {
        let sf = reg.source_from.as_ref().expect("filtered");
        if !spec.registers.iter().any(|r| r.name == sf.register) {
            bail!(
                "register '{}' source_from register '{}' is not a declared register",
                reg.name,
                sf.register
            );
        }
        if sf.mask == 0 {
            bail!(
                "register '{}' source_from mask is 0 — the mux could never switch",
                reg.name
            );
        }
        if sf.table.is_empty() {
            bail!(
                "register '{}' source_from declares an empty table — it selects nothing",
                reg.name
            );
        }
    }
    // A field's `scale_from` reads the same register file a register's does.
    for reg in &spec.registers {
        for f in &reg.fields {
            for sf in &f.scale_from {
                if !spec.registers.iter().any(|r| r.name == sf.register) {
                    bail!(
                        "register '{}' field '{}' scale_from register '{}' is not a declared \
                         register",
                        reg.name,
                        f.source,
                        sf.register
                    );
                }
            }
        }
    }
    // Hybrid auto-increment. Every failure here is silent otherwise: a jump on a
    // device whose pointer never walks does nothing, two jumps from one address
    // make the walk depend on declaration order, and a jump to itself parks the
    // pointer forever on one byte.
    if !spec.auto_increment_map.is_empty() {
        if !spec.auto_increment {
            bail!(
                "behavior.i2c declares auto_increment_map but auto_increment is false — the \
                 pointer never walks, so the jump could never be taken"
            );
        }
        for (i, m) in spec.auto_increment_map.iter().enumerate() {
            if m.from == m.to {
                bail!(
                    "auto_increment_map entry {i} jumps {:#06x} to itself — the pointer would \
                     never leave that byte",
                    m.from
                );
            }
            if spec.auto_increment_map[..i]
                .iter()
                .any(|e| e.from == m.from)
            {
                bail!(
                    "auto_increment_map declares {:#06x} twice — which jump wins would depend \
                     on declaration order",
                    m.from
                );
            }
        }
    }
    for pc in spec.registers.iter().filter_map(|r| r.popcount.as_ref()) {
        for name in &pc.registers {
            if !spec.registers.iter().any(|r| &r.name == name) {
                bail!("popcount source '{name}' is not a declared register");
            }
        }
    }
    // `zero_when` power-gates. A mistake here is the silent-stall class the
    // `data_ready` validation exists for: the gate would never fire (or could
    // never be lifted), and the model would look faithful while behaving like
    // the un-gated part it replaced.
    for reg in spec.registers.iter() {
        if reg.zero_when.is_some() && reg.zero_unless.is_some() {
            bail!(
                "register '{}' declares both zero_when and zero_unless — a gate has one \
                 polarity, and the two together say the part is both on and off",
                reg.name
            );
        }
    }
    for reg in spec
        .registers
        .iter()
        .filter(|r| r.zero_when.is_some() || r.zero_unless.is_some())
    {
        // ONE branch for both polarities: `zero_unless` needs firmware to be
        // able to SET the bit and `zero_when` to be able to CLEAR it, and both
        // are the same question — can firmware write it at all.
        let (key, z) = match (&reg.zero_when, &reg.zero_unless) {
            (Some(z), _) => ("zero_when", z),
            (_, Some(z)) => ("zero_unless", z),
            _ => unreachable!("filtered"),
        };
        let gate = match spec.registers.iter().find(|r| r.name == z.register) {
            Some(g) => g,
            None => bail!(
                "register '{}' {key} register '{}' is not a declared register",
                reg.name,
                z.register
            ),
        };
        if z.mask == 0 {
            bail!(
                "register '{}' {key} mask is 0 — the gate could never fire",
                reg.name
            );
        }
        if z.register == reg.name {
            bail!(
                "register '{}' {key} gates itself — the gate would erase the very bits \
                 that control it",
                reg.name
            );
        }
        // Firmware must be able to LIFT the gate, or the register is dead: a
        // read-only (or write-masked) gate bit no driver can clear is a part
        // that can never report a measurement.
        let writable = match (gate.access, gate.write_mask) {
            (labwired_config::RegisterAccess::R, _) => 0,
            (labwired_config::RegisterAccess::Rw, Some(mask)) => mask,
            (labwired_config::RegisterAccess::Rw, None) => u32::MAX,
        };
        if z.mask & !writable != 0 {
            bail!(
                "register '{}' {key} mask {:#x} includes bits firmware cannot write in '{}' \
                 — the part could never be powered on",
                reg.name,
                z.mask,
                z.register
            );
        }
    }
    for t in &spec.indexed_tables {
        for (role, name) in [
            ("index_register", &t.index_register),
            ("strobe_register", &t.strobe_register),
            ("data_register", &t.data_register),
        ] {
            if !spec.registers.iter().any(|r| &r.name == name) {
                bail!(
                    "indexed_table '{}' {role} '{name}' is not a declared register",
                    t.name
                );
            }
        }
        if t.strobe_mask == 0 {
            bail!(
                "indexed_table '{}' has an empty strobe_mask (the fetch could never be observed)",
                t.name
            );
        }
        // The strobe is the device's answer, not firmware's: if firmware could
        // write those bits it could forge a completed fetch, and a driver that
        // never really waited would appear to work.
        let strobe = spec
            .registers
            .iter()
            .find(|r| r.name == t.strobe_register)
            .expect("checked above");
        let writable = match (strobe.access, strobe.write_mask) {
            (labwired_config::RegisterAccess::R, _) => 0,
            (labwired_config::RegisterAccess::Rw, Some(mask)) => mask,
            (labwired_config::RegisterAccess::Rw, None) => u32::MAX,
        };
        if t.strobe_mask & writable != 0 {
            bail!(
                "indexed_table '{}' strobe_mask {:#x} overlaps bits firmware may write in '{}' — \
                 the strobe must be model-owned (narrow its write_mask)",
                t.name,
                t.strobe_mask,
                t.strobe_register
            );
        }
        // The master arms the fetch by writing the strobe, so it must be
        // writable at all.
        if strobe.access != labwired_config::RegisterAccess::Rw {
            bail!(
                "indexed_table '{}' strobe_register '{}' is read-only — firmware could never \
                 arm a fetch",
                t.name,
                t.strobe_register
            );
        }
    }
    if let Some(rf) = &spec.register_file {
        if rf.size == 0 || rf.size > 65536 {
            bail!("register_file.size {} outside 1..=65536", rf.size);
        }
        for &off in rf.reset.keys() {
            if off as usize >= rf.size {
                bail!(
                    "register_file reset offset {off:#x} outside the file (size {:#x})",
                    rf.size
                );
            }
        }
        if let AutoIncrement::WhenFieldSet { addr, .. } = &rf.auto_increment {
            if *addr as usize >= rf.size {
                bail!("auto_increment enable register {addr:#x} outside the register file");
            }
        }
        for o in &spec.observables {
            let span = o.value.u12_compose.lo_rel.max(o.value.u12_compose.hi_rel) as usize;
            let last =
                o.base as usize + o.stride as usize * (o.channels.max(1) as usize - 1) + span;
            if last >= rf.size {
                bail!(
                    "observable '{}' channel block ends at {last:#x}, outside register_file (size {:#x})",
                    o.name,
                    rf.size
                );
            }
        }
    }
    // Every `read_complete` update must name a real register (by pointer or name).
    for u in &spec.updates {
        let rc = &u.trigger.read_complete;
        let ok = match (&rc.pointer, &rc.register) {
            (Some(p), _) => spec.registers.iter().any(|r| r.addr == *p),
            (None, Some(name)) => spec.registers.iter().any(|r| &r.name == name),
            (None, None) => false,
        };
        if !ok {
            bail!("update read_complete trigger does not name a declared register");
        }
    }
    if !spec.commands.is_empty() && !matches!(spec.code_width, 1 | 2) {
        bail!(
            "command device has code_width {} — only 1 (single-byte opcode) or 2 \
             (16-bit opcode) are supported",
            spec.code_width
        );
    }
    // A command device's response word may pack fields that straddle byte
    // boundaries. Both halves of that are load errors rather than silent
    // truncation: a word wider than the u64 accumulator, and a field that hangs
    // off the end of its word.
    //
    // `state:` / `set_state:` / `response_when:` are validated here too: a
    // condition or assignment that names an undeclared state variable would
    // silently never match (the part would answer the wrong variant forever),
    // which is the same class of bug as a ready bit that never appears.
    for var in &spec.state {
        if var.name.is_empty() {
            bail!("behavior.i2c declares a state variable with an empty name");
        }
        if spec.state.iter().filter(|v| v.name == var.name).count() > 1 {
            bail!("behavior.i2c declares state '{}' more than once", var.name);
        }
    }
    let state_names = |name: &str, cmd: &str, what: &str| -> Result<()> {
        if !spec.state.iter().any(|v| v.name == name) {
            bail!(
                "command '{cmd}' {what} refers to undeclared state '{name}' — add it under \
                 behavior.i2c.state"
            );
        }
        Ok(())
    };
    for cmd in &spec.commands {
        for set in &cmd.set_state {
            state_names(&set.name, &cmd.name, "set_state")?;
            if !set.param && set.to.is_none() {
                bail!(
                    "command '{}' set_state '{}' gives neither `to:` nor `param: true` — it \
                     would assign nothing",
                    cmd.name,
                    set.name
                );
            }
            if set.param && set.to.is_some() {
                bail!(
                    "command '{}' set_state '{}' sets both `to:` and `param: true` — the \
                     parameter word would be ignored",
                    cmd.name,
                    set.name
                );
            }
            if !set.param && (set.absent.is_some() || set.mask.is_some()) {
                bail!(
                    "command '{}' set_state '{}' gives `absent:`/`mask:` without `param: true` — \
                     both shape the parameter word, which this assignment never reads",
                    cmd.name,
                    set.name
                );
            }
        }
        for branch in &cmd.response_when {
            if branch.when.is_empty() {
                bail!(
                    "command '{}' has a response_when branch with no conditions — it would \
                     always match; use the unconditional response: list",
                    cmd.name
                );
            }
            for cond in &branch.when {
                state_names(&cond.name, &cmd.name, "response_when")?;
            }
        }
        for word in command_response_lists(cmd).flatten() {
            if word.float32 {
                if word.width != 4 {
                    bail!(
                        "command '{}' has a float32 response word of {} bytes — an IEEE-754 \
                         binary32 is exactly 4",
                        cmd.name,
                        word.width
                    );
                }
                if !word.fields.is_empty() {
                    bail!(
                        "command '{}' float32 response word also declares fields: — a float has \
                         no bit-field layout",
                        cmd.name
                    );
                }
                if word.source.is_none() && word.const_value.is_none() {
                    bail!(
                        "command '{}' float32 response word declares neither source: nor const: — \
                         there is no number to send",
                        cmd.name
                    );
                }
                continue;
            }
            if word.fields.is_empty() {
                continue;
            }
            if word.width == 0 || word.width > 8 {
                bail!(
                    "command '{}' has a {}-byte response word with fields:; a packed word is \
                     1..=8 bytes",
                    cmd.name,
                    word.width
                );
            }
            let bits = 8 * u32::from(word.width);
            for f in &word.fields {
                if u32::from(f.shift) + u32::from(f.width_bits) > bits {
                    bail!(
                        "command '{}': response field '{}' (shift {}, width_bits {}) does not fit \
                         in the {}-bit word",
                        cmd.name,
                        f.source,
                        f.shift,
                        f.width_bits,
                        bits
                    );
                }
            }
        }
    }
    if let Some(c) = spec.crc8 {
        // A checksum over the first N ANSWER bytes needs N answer bytes. The
        // longest response the commands build is the bound — a shorter one
        // would checksum bytes the part never sent, which is a literal wearing
        // a checksum's name.
        if let Crc8Covers::Bytes(n) = c.covers {
            if n == 0 {
                bail!(
                    "behavior.i2c declares crc8.covers: {{ bytes: 0 }} — a checksum over nothing"
                );
            }
            if spec.commands.is_empty() {
                bail!(
                    "behavior.i2c declares crc8.covers: {{ bytes: {n} }} but no commands — a \
                     byte-count checksum frames a command RESPONSE"
                );
            }
            // EVERY command that answers must answer at least `n` bytes. A
            // write-only command answers none and is exempt — it gets no
            // checksum at all.
            let mut any = false;
            for cmd in &spec.commands {
                let len: usize = command_response_lists(cmd)
                    .map(|words| words.iter().map(|w| usize::from(w.width)).sum::<usize>())
                    .max()
                    .unwrap_or(0);
                if len == 0 {
                    continue;
                }
                any = true;
                if usize::from(n) > len {
                    bail!(
                        "behavior.i2c declares crc8.covers: {{ bytes: {n} }} but command '{}' \
                         answers only {len} bytes",
                        cmd.name
                    );
                }
            }
            if !any {
                bail!(
                    "behavior.i2c declares crc8.covers: {{ bytes: {n} }} but no command answers \
                     anything"
                );
            }
        }
        if c.covers == Crc8Covers::Response {
            for cmd in &spec.commands {
                for word in command_response_lists(cmd).flatten() {
                    if word.width % 2 != 0 {
                        bail!(
                            "command '{}' has an odd-width response word ({}); CRC-8 framing is \
                             computed per 16-bit word",
                            cmd.name,
                            word.width
                        );
                    }
                }
            }
        }
        // An SMBus PEC covers `[addr·W, command, addr·R, data…]`, so it is a
        // property of a COMMAND transaction. On a register device there is no
        // command byte to checksum and the key would parse and do nothing.
        if c.covers == Crc8Covers::Transaction && spec.commands.is_empty() {
            bail!(
                "behavior.i2c declares crc8.covers: transaction but no commands — an SMBus PEC \
                 covers the command byte the master wrote, so it needs a command device"
            );
        }
    }
    Ok(())
}

// ─── Owned discovery channels ──────────────────────────────────────────────

/// Copy descriptor inputs into a table whose strings have the owner's lifetime.
pub(crate) fn owned_channels(
    descriptor: &DeviceDescriptor,
) -> std::borrow::Cow<'static, [InputChannel]> {
    let Some(metadata) = &descriptor.metadata else {
        return std::borrow::Cow::Borrowed(&[]);
    };
    let implicit_default = (!metadata.explicit_input_defaults).then_some(0.0);
    let channels: Vec<InputChannel> = metadata
        .inputs
        .iter()
        .map(|i| InputChannel {
            key: std::borrow::Cow::Owned(i.key.clone()),
            label: std::borrow::Cow::Owned(i.label.clone()),
            unit: std::borrow::Cow::Owned(i.unit.clone()),
            min: i.min,
            max: i.max,
            default: i.default.or(implicit_default),
        })
        .collect();
    std::borrow::Cow::Owned(channels)
}

// ─── PeripheralKit registration ────────────────────────────────────────────

use crate::peripherals::kit::{
    AttachCtx, Category, ConfigKey, ConfigType, KitMetadata, LabRef, PeripheralKit, Transport,
};

/// A [`PeripheralKit`] backed by a declarative `i2c_device` descriptor — one
/// instance per YAML device. Metadata belongs to the kit; each attached model
/// receives its own channel table so the kit can be dropped after attachment.
///
/// Phase 1 ships the machinery but registers no real parts: no instance is
/// added to [`crate::peripherals::kit::registry::KITS`], so the offline
/// peripherals manifest is unchanged.
pub struct DeclarativeI2cKit {
    descriptor: DeviceDescriptor,
    channels: std::borrow::Cow<'static, [InputChannel]>,
    metadata: KitMetadata,
}

impl DeclarativeI2cKit {
    pub fn from_yaml(yaml: &str) -> Result<Self> {
        let descriptor = DeviceDescriptor::from_yaml(yaml)?;
        validate_descriptor(&descriptor)?;
        let spec = descriptor
            .behavior
            .i2c
            .as_ref()
            .context("declarative i2c kit is missing behavior.i2c")?;
        let default_address = spec.default_address;

        let channels = owned_channels(&descriptor);
        let metadata = owned_metadata(&descriptor, channels.clone(), default_address);
        Ok(Self {
            descriptor,
            channels,
            metadata,
        })
    }
}

/// Map a descriptor's `config_keys[].ty` string onto a [`ConfigType`].
/// Unknown spellings fall back to `Str` (the most permissive display type).
pub(super) fn config_type_from_str(ty: &str) -> ConfigType {
    match ty {
        "int" => ConfigType::Int,
        "float" => ConfigType::Float,
        "bool" => ConfigType::Bool,
        _ => ConfigType::Str,
    }
}

/// Derive owned kit metadata from the descriptor's display metadata.
fn owned_metadata(
    descriptor: &DeviceDescriptor,
    channels: std::borrow::Cow<'static, [InputChannel]>,
    default_address: u8,
) -> KitMetadata {
    let meta = descriptor.metadata.as_ref();
    let owned_text = |s: String| -> std::borrow::Cow<'static, str> { std::borrow::Cow::Owned(s) };
    let label = meta
        .and_then(|m| m.label.clone())
        .unwrap_or_else(|| descriptor.r#type.clone());
    let summary = meta
        .and_then(|m| m.summary.clone())
        .unwrap_or_else(|| "Declarative I²C device.".to_string());
    // Long-form detail: explicit `metadata.detail` if given, else the summary
    // (the pre-existing declarative-kit fallback).
    let detail = meta
        .and_then(|m| m.detail.clone())
        .unwrap_or_else(|| summary.clone());

    // Config keys: an explicit `metadata.config_keys` is taken as the COMPLETE
    // set (it may list `i2c_address` itself); otherwise synthesise the lone
    // `i2c_address` key from the default address.
    let declared_keys = meta.map(|m| m.config_keys.as_slice()).unwrap_or(&[]);
    let config_keys: std::borrow::Cow<'static, [ConfigKey]> = if declared_keys.is_empty() {
        std::borrow::Cow::Owned(vec![ConfigKey {
            name: std::borrow::Cow::Borrowed("i2c_address"),
            ty: ConfigType::Int,
            doc: owned_text(format!(
                "7-bit slave address. Defaults to 0x{default_address:02x}."
            )),
        }])
    } else {
        std::borrow::Cow::Owned(
            declared_keys
                .iter()
                .map(|k| ConfigKey {
                    name: owned_text(k.name.clone()),
                    ty: config_type_from_str(&k.ty),
                    doc: owned_text(k.doc.clone()),
                })
                .collect::<Vec<_>>(),
        )
    };

    // Labs: mirror any declared starter labs verbatim.
    let declared_labs = meta.map(|m| m.labs.as_slice()).unwrap_or(&[]);
    let labs: std::borrow::Cow<'static, [LabRef]> = std::borrow::Cow::Owned(
        declared_labs
            .iter()
            .map(|l| LabRef {
                board_id: owned_text(l.board_id.clone()),
                chip: owned_text(l.chip.clone()),
                example_dir: owned_text(l.example_dir.clone()),
                demo_elf: owned_text(l.demo_elf.clone()),
            })
            .collect::<Vec<_>>(),
    );

    KitMetadata {
        device_type: owned_text(descriptor.r#type.clone()),
        label: owned_text(label),
        summary: owned_text(summary),
        detail: owned_text(detail),
        transport: Transport::I2c,
        category: Category::I2c,
        config_keys,
        labs,
        inputs: channels,
    }
}

/// [`owned_metadata`]'s GPIO twin: a pins-only descriptor has no I²C address, so
/// there is no synthesised `i2c_address` key and the transport is the GPIO
/// group. Everything else — label, summary, detail, `config_keys`, labs and
/// stimulus channels — is mirrored from the descriptor exactly the same way, so
/// a part reads identically in the manifest whichever primitive it uses.
pub(crate) fn owned_gpio_metadata(
    descriptor: &DeviceDescriptor,
    channels: std::borrow::Cow<'static, [InputChannel]>,
) -> KitMetadata {
    owned_pinlike_metadata(
        descriptor,
        channels,
        Transport::GpioGroup,
        Category::Gpio,
        "Declarative GPIO device.",
    )
}

/// Same, for a declarative `uart_device`: a part with no register map and no
/// pads, whose whole interface is the byte stream. It takes the SAME path as
/// the GPIO one because the only thing that differs is the transport label the
/// manifest shows — writing it twice is how the two would come to disagree
/// about which `config_keys` a descriptor may declare.
pub(crate) fn owned_uart_metadata(
    descriptor: &DeviceDescriptor,
    channels: std::borrow::Cow<'static, [InputChannel]>,
) -> KitMetadata {
    owned_pinlike_metadata(
        descriptor,
        channels,
        Transport::Uart,
        Category::Uart,
        "Declarative UART device.",
    )
}

/// Same, for a declarative `i2s_device`: serial-audio slave attached on a
/// controller's SPI/I²S peripheral slot.
pub(crate) fn owned_i2s_metadata(
    descriptor: &DeviceDescriptor,
    channels: std::borrow::Cow<'static, [InputChannel]>,
) -> KitMetadata {
    owned_pinlike_metadata(
        descriptor,
        channels,
        Transport::Spi,
        Category::Spi,
        "Declarative I²S device.",
    )
}

/// The shared body: a descriptor with no `i2c:`/`spi:` block, so there is no
/// address to synthesise a `config_keys` entry from and the declared list is
/// taken as the complete set.
fn owned_pinlike_metadata(
    descriptor: &DeviceDescriptor,
    channels: std::borrow::Cow<'static, [InputChannel]>,
    transport: Transport,
    category: Category,
    default_summary: &str,
) -> KitMetadata {
    let meta = descriptor.metadata.as_ref();
    let owned_text = |s: String| -> std::borrow::Cow<'static, str> { std::borrow::Cow::Owned(s) };
    let label = meta
        .and_then(|m| m.label.clone())
        .unwrap_or_else(|| descriptor.r#type.clone());
    let summary = meta
        .and_then(|m| m.summary.clone())
        .unwrap_or_else(|| default_summary.to_string());
    let detail = meta
        .and_then(|m| m.detail.clone())
        .unwrap_or_else(|| summary.clone());
    let config_keys: std::borrow::Cow<'static, [ConfigKey]> = std::borrow::Cow::Owned(
        meta.map(|m| m.config_keys.as_slice())
            .unwrap_or(&[])
            .iter()
            .map(|k| ConfigKey {
                name: owned_text(k.name.clone()),
                ty: config_type_from_str(&k.ty),
                doc: owned_text(k.doc.clone()),
            })
            .collect::<Vec<_>>(),
    );
    let labs: std::borrow::Cow<'static, [LabRef]> = std::borrow::Cow::Owned(
        meta.map(|m| m.labs.as_slice())
            .unwrap_or(&[])
            .iter()
            .map(|l| LabRef {
                board_id: owned_text(l.board_id.clone()),
                chip: owned_text(l.chip.clone()),
                example_dir: owned_text(l.example_dir.clone()),
                demo_elf: owned_text(l.demo_elf.clone()),
            })
            .collect::<Vec<_>>(),
    );
    KitMetadata {
        device_type: owned_text(descriptor.r#type.clone()),
        label: owned_text(label),
        summary: owned_text(summary),
        detail: owned_text(detail),
        transport,
        category,
        config_keys,
        labs,
        inputs: channels,
    }
}

impl PeripheralKit for DeclarativeI2cKit {
    fn metadata(&self) -> &KitMetadata {
        &self.metadata
    }

    fn attach(&self, ctx: &mut AttachCtx<'_>) -> Result<()> {
        let spec = self
            .descriptor
            .behavior
            .i2c
            .as_ref()
            .context("declarative i2c kit is missing behavior.i2c")?;
        let address = ctx.i2c_address_or(spec.default_address)?;
        let mut device =
            GenericI2cDevice::from_descriptor(&self.descriptor, address, self.channels.clone())?;
        // Honour `config:` overrides that seed an input channel (e.g. a `lux`
        // seed), matching how a hand-written kit seeded its initial reading.
        device.seed_from_config(|key| ctx.config_f64(key));
        // Tier 2: bind `outputs:` roles to pads BEFORE the device goes in, so a
        // wiring error is reported against the placement rather than leaving a
        // device attached with an interrupt line that goes nowhere.
        ctx.bind_output_pins(&self.descriptor)?;
        if let Some(rules) = &mut device.rules {
            rules.restrict_pin_delivery(ctx.bound_output_roles());
        }
        ctx.attach_i2c_device(Box::new(device))
    }
}

// ─── Registry statics ──────────────────────────────────────────────────────
//
// A `DeclarativeI2cKit` is parsed from YAML at runtime, but the registry
// (`registry::KITS`) is a const slice of `&'static dyn PeripheralKit`. A
// `static LazyLock<DeclarativeI2cKit>` is the const-initialisable cell that
// bridges the two: the descriptor is parsed once on first access, and the
// `PeripheralKit` impl below forwards through it. Real parts get one static
// each here and one line in `registry::KITS`; the descriptor lives entirely in
// `configs/devices/*.yaml`.

use std::sync::LazyLock;

impl PeripheralKit for LazyLock<DeclarativeI2cKit> {
    fn metadata(&self) -> &KitMetadata {
        LazyLock::force(self).metadata()
    }
    fn attach(&self, ctx: &mut AttachCtx<'_>) -> Result<()> {
        LazyLock::force(self).attach(ctx)
    }
}

/// Sensirion SHT31 temperature + humidity sensor (declarative `sht31.yaml`).
pub static SHT31_KIT: LazyLock<DeclarativeI2cKit> = LazyLock::new(|| {
    DeclarativeI2cKit::from_yaml(
        labwired_config::embedded_device_yaml("sht31").expect("sht31 descriptor is embedded"),
    )
    .expect("sht31.yaml is a valid declarative i2c descriptor")
});

/// Microchip MCP9808 temperature sensor (declarative `mcp9808.yaml`).
pub static MCP9808_KIT: LazyLock<DeclarativeI2cKit> = LazyLock::new(|| {
    DeclarativeI2cKit::from_yaml(
        labwired_config::embedded_device_yaml("mcp9808").expect("mcp9808 descriptor is embedded"),
    )
    .expect("mcp9808.yaml is a valid declarative i2c descriptor")
});

/// ROHM BH1750 ambient-light sensor (declarative `bh1750.yaml`).
pub static BH1750_KIT: LazyLock<DeclarativeI2cKit> = LazyLock::new(|| {
    DeclarativeI2cKit::from_yaml(
        labwired_config::embedded_device_yaml("bh1750").expect("bh1750 descriptor is embedded"),
    )
    .expect("bh1750.yaml is a valid declarative i2c descriptor")
});

/// Aosong AHT20 temperature + humidity sensor (declarative `aht20.yaml`).
///
/// Migrated from the hand-written `components::aht20::Aht20`, which is DELETED
/// rather than kept as an oracle: its BUSY bit was a stated THUNK (a count of
/// status reads, not elapsed time) and its measurement was a constant, so an
/// oracle would be asserting both. `tests/aht20_migration_parity.rs` reproduces
/// it verbatim and names every difference.
pub static AHT20_KIT: LazyLock<DeclarativeI2cKit> = LazyLock::new(|| {
    DeclarativeI2cKit::from_yaml(
        labwired_config::embedded_device_yaml("aht20").expect("aht20 descriptor is embedded"),
    )
    .expect("aht20.yaml is a valid declarative i2c descriptor")
});

/// Vishay VEML7700 ambient-light sensor (declarative `veml7700.yaml`). Migrated
/// from a hand-written model, deleted in V3 Phase 0; its transcripts are pinned
/// as goldens in `tests/device_parity/veml7700_migration_parity.rs`. The register-pointer
/// wire protocol, the gain × integration-time resolution table, and the manifest
/// metadata all live in the descriptor.
pub static VEML7700_KIT: LazyLock<DeclarativeI2cKit> = LazyLock::new(|| {
    DeclarativeI2cKit::from_yaml(
        labwired_config::embedded_device_yaml("veml7700").expect("veml7700 descriptor is embedded"),
    )
    .expect("veml7700.yaml is a valid declarative i2c descriptor")
});

/// TI TMP102 temperature sensor (declarative `tmp102.yaml`, register-pointer +
/// self-driving drift). Migrated from the hand-written
/// [`super::super::esp32s3::tmp102::Tmp102`] model, which now survives only as
/// the byte-parity oracle (see `pca9685_tmp102_parity.rs`).
pub static TMP102_KIT: LazyLock<DeclarativeI2cKit> = LazyLock::new(|| {
    DeclarativeI2cKit::from_yaml(
        labwired_config::embedded_device_yaml("tmp102").expect("tmp102 descriptor is embedded"),
    )
    .expect("tmp102.yaml is a valid declarative i2c descriptor")
});

/// NXP PCA9685 16-channel PWM controller (declarative `pca9685.yaml`,
/// byte-addressable register file + `servo_angle` observable). Migrated from a
/// hand-written model, deleted in V3 Phase 0; its transcripts are pinned as
/// goldens in `tests/device_parity/pca9685_tmp102_parity.rs`.
pub static PCA9685_KIT: LazyLock<DeclarativeI2cKit> = LazyLock::new(|| {
    DeclarativeI2cKit::from_yaml(
        labwired_config::embedded_device_yaml("pca9685").expect("pca9685 descriptor is embedded"),
    )
    .expect("pca9685.yaml is a valid declarative i2c descriptor")
});

/// Vishay VCNL4010 proximity + ambient sensor (declarative `vcnl4010.yaml`).
/// Written declaratively from the start — there is no hand-written model to
/// migrate from and none is needed: the part is a register map plus two input
/// channels. Its address 0x13 is fixed in silicon, so more than one on a bus
/// requires a [`super::tca9548a::Tca9548a`] switch; see
/// `tests/vcnl4010_bay_occupancy.rs` for that topology driven end to end.
pub static VCNL4010_KIT: LazyLock<DeclarativeI2cKit> = LazyLock::new(|| {
    DeclarativeI2cKit::from_yaml(
        labwired_config::embedded_device_yaml("vcnl4010").expect("vcnl4010 descriptor is embedded"),
    )
    .expect("vcnl4010.yaml is a valid declarative i2c descriptor")
});

/// NXP PCF8574 8-bit I/O expander (declarative `pcf8574.yaml`) — the first
/// TIER-2 port: an I²C write moves eight PADS, through `outputs:` and rules.
///
/// Migrated from the hand-written [`super::pcf8574::Pcf8574`], which is DELETED
/// rather than kept as an oracle; `tests/pcf8574_migration_parity.rs` holds the
/// transcript it produced, which this descriptor reproduces byte for byte, and
/// names the one thing that is new (the pads move at all).
pub static PCF8574_KIT: LazyLock<DeclarativeI2cKit> = LazyLock::new(|| {
    DeclarativeI2cKit::from_yaml(
        labwired_config::embedded_device_yaml("pcf8574").expect("pcf8574 descriptor is embedded"),
    )
    .expect("pcf8574.yaml is a valid declarative i2c descriptor")
});

/// ST VL53L0X laser time-of-flight sensor (declarative `vl53l0x.yaml`).
///
/// Migrated from a hand-written model that is DELETED rather than kept as a
/// parity oracle, because one behaviour deliberately changed: that model's
/// ready flag latched on the first start with no conversion time, where this
/// one follows ST's 33 ms timing budget and clears on acknowledge. An oracle
/// asserting the old behaviour would be asserting the bug.
/// `tests/vl53l0x_migration_parity.rs` holds the transcripts that must stay
/// identical and states the one that must not.
pub static VL53L0X_KIT: LazyLock<DeclarativeI2cKit> = LazyLock::new(|| {
    DeclarativeI2cKit::from_yaml(
        labwired_config::embedded_device_yaml("vl53l0x").expect("vl53l0x descriptor is embedded"),
    )
    .expect("vl53l0x.yaml is a valid declarative i2c descriptor")
});

/// ST VL53L1X laser time-of-flight sensor (declarative `vl53l1x.yaml`).
///
/// The VL53L0X's sibling, with a 16-bit register index. Migrated from a
/// hand-written model that is DELETED rather than kept as a parity oracle: the
/// one behaviour that changed is where the millimetre channel is rounded (the
/// model rounded the QUESTION to a whole millimetre before encoding; the
/// descriptor rounds the ANSWER), so an oracle would be asserting the coarser
/// of the two. `tests/vl53l1x_migration_parity.rs` holds the transcripts that
/// must stay identical and states the one that must not.
pub static VL53L1X_KIT: LazyLock<DeclarativeI2cKit> = LazyLock::new(|| {
    DeclarativeI2cKit::from_yaml(
        labwired_config::embedded_device_yaml("vl53l1x").expect("vl53l1x descriptor is embedded"),
    )
    .expect("vl53l1x.yaml is a valid declarative i2c descriptor")
});

/// Bosch BNO055 9-DoF orientation IMU (declarative `bno055.yaml`).
///
/// Migrated from a hand-written model that is DELETED rather than kept as a
/// parity oracle: the one behaviour that changed is the bank select's mask (the
/// model stored `PAGE_ID & 0x01`, the engine's bank select takes the byte as
/// written), which the datasheet leaves undefined for every value but 0 and 1.
/// `tests/bno055_migration_parity.rs` holds the transcripts that must stay
/// identical and states the one that must not.
pub static BNO055_KIT: LazyLock<DeclarativeI2cKit> = LazyLock::new(|| {
    DeclarativeI2cKit::from_yaml(
        labwired_config::embedded_device_yaml("bno055").expect("bno055 descriptor is embedded"),
    )
    .expect("bno055.yaml is a valid declarative i2c descriptor")
});

/// Bosch BMP280 pressure + temperature sensor (declarative `bmp280.yaml`).
///
/// Migrated from a hand-written model that is DELETED rather than kept as a
/// parity oracle: the one behaviour that changed is that the RESET register
/// (0xE0) no longer stores the byte written to it, which the model could not
/// observe because it had no read arm for the address at all.
/// `tests/bmp280_migration_parity.rs` holds the transcripts that must stay
/// identical and states the one that must not.
///
/// ⚠️ This part's raw ADC words are CONSTANTS and it has no stimulus channels,
/// exactly as the model it replaces. The descriptor's own header says what
/// driving it would take.
pub static BMP280_KIT: LazyLock<DeclarativeI2cKit> = LazyLock::new(|| {
    DeclarativeI2cKit::from_yaml(
        labwired_config::embedded_device_yaml("bmp280").expect("bmp280 descriptor is embedded"),
    )
    .expect("bmp280.yaml is a valid declarative i2c descriptor")
});

/// Bosch BME280 environmental sensor (declarative `bme280.yaml`).
pub static BME280_KIT: LazyLock<DeclarativeI2cKit> = LazyLock::new(|| {
    DeclarativeI2cKit::from_yaml(
        labwired_config::embedded_device_yaml("bme280").expect("bme280 descriptor is embedded"),
    )
    .expect("bme280.yaml is a valid declarative i2c descriptor")
});

/// ams AS5600 magnetic rotary encoder (declarative `as5600.yaml`).
///
/// Migrated from a hand-written model that is DELETED rather than kept as a
/// parity oracle: it discarded every configuration write, so an oracle
/// asserting the old behaviour would be asserting the bug.
/// `tests/as5600_migration_parity.rs` holds the transcripts that must stay
/// identical and states the one that must not.
pub static AS5600_KIT: LazyLock<DeclarativeI2cKit> = LazyLock::new(|| {
    DeclarativeI2cKit::from_yaml(
        labwired_config::embedded_device_yaml("as5600").expect("as5600 descriptor is embedded"),
    )
    .expect("as5600.yaml is a valid declarative i2c descriptor")
});

/// Sensirion SHT30 temperature + humidity sensor (declarative `sht30.yaml`,
/// command device with Sensirion CRC-8 framing). Migrated from a hand-written
/// model that answered EVERY opcode with a measurement frame; see
/// `tests/sht30_migration_parity.rs`.
/// Microchip CAP1188 capacitive touch controller (declarative `cap1188.yaml`).
pub static CAP1188_KIT: LazyLock<DeclarativeI2cKit> = LazyLock::new(|| {
    DeclarativeI2cKit::from_yaml(
        labwired_config::embedded_device_yaml("cap1188").expect("cap1188 descriptor is embedded"),
    )
    .expect("cap1188.yaml is a valid declarative i2c descriptor")
});

/// Bosch BMI270 6-axis IMU (declarative `bmi270.yaml`).
pub static BMI270_KIT: LazyLock<DeclarativeI2cKit> = LazyLock::new(|| {
    DeclarativeI2cKit::from_yaml(
        labwired_config::embedded_device_yaml("bmi270").expect("bmi270 descriptor is embedded"),
    )
    .expect("bmi270.yaml is a valid declarative i2c descriptor")
});

/// Sensirion SCD41 CO₂ sensor (declarative `scd41.yaml`).
pub static SCD41_KIT: LazyLock<DeclarativeI2cKit> = LazyLock::new(|| {
    DeclarativeI2cKit::from_yaml(
        labwired_config::embedded_device_yaml("scd41").expect("scd41 descriptor is embedded"),
    )
    .expect("scd41.yaml is a valid declarative i2c descriptor")
});

/// Sensirion SGP41 VOC/NOx sensor (declarative `sgp41.yaml`).
pub static SGP41_KIT: LazyLock<DeclarativeI2cKit> = LazyLock::new(|| {
    DeclarativeI2cKit::from_yaml(
        labwired_config::embedded_device_yaml("sgp41").expect("sgp41 descriptor is embedded"),
    )
    .expect("sgp41.yaml is a valid declarative i2c descriptor")
});

/// Sensirion SPS30 particulate-matter sensor. Unlike the other Sensirion parts
/// it answers in two wire shapes chosen by the `start_measurement` parameter
/// word (float32 vs uint16), which the descriptor expresses as `state:` plus
/// `response_when:` rather than a part-named branch in the engine.
pub static SPS30_KIT: LazyLock<DeclarativeI2cKit> = LazyLock::new(|| {
    DeclarativeI2cKit::from_yaml(
        labwired_config::embedded_device_yaml("sps30").expect("sps30 descriptor is embedded"),
    )
    .expect("sps30.yaml is a valid declarative i2c descriptor")
});

/// NXP PN532 I²C NFC controller probe shell (declarative `pn532.yaml`).
/// Uses the generic `stream_responses:` I²C primitive (pattern match anywhere
/// in the write stream -> literal reply buffer).
pub static PN532_KIT: LazyLock<DeclarativeI2cKit> = LazyLock::new(|| {
    DeclarativeI2cKit::from_yaml(
        labwired_config::embedded_device_yaml("pn532").expect("pn532 descriptor is embedded"),
    )
    .expect("pn532.yaml is a valid declarative i2c descriptor")
});

pub static SHT30_KIT: LazyLock<DeclarativeI2cKit> = LazyLock::new(|| {
    DeclarativeI2cKit::from_yaml(
        labwired_config::embedded_device_yaml("sht30").expect("sht30 descriptor is embedded"),
    )
    .expect("sht30.yaml is a valid declarative i2c descriptor")
});

/// Atmel AT24C256 serial EEPROM (declarative `at24c256.yaml`) — the
/// byte-addressable register file with a 16-bit pointer (`pointer_width: 2`)
/// and page-wrapped writes (`write_page`). Migrated from a hand-written model
/// whose sequential write ran straight through the array; see
/// `tests/at24c256_migration_parity.rs`.
pub static AT24C256_KIT: LazyLock<DeclarativeI2cKit> = LazyLock::new(|| {
    DeclarativeI2cKit::from_yaml(
        labwired_config::embedded_device_yaml("at24c256").expect("at24c256 descriptor is embedded"),
    )
    .expect("at24c256.yaml is a valid declarative i2c descriptor")
});

/// TI TMP117 high-accuracy temperature sensor (declarative `tmp117.yaml`,
/// register-pointer device with 16-bit big-endian words). Migrated from a
/// hand-written model whose DATA_READY bit tracked host stimulus rather than
/// conversion, so firmware that polled it before driving one spun forever; see
/// `tests/tmp117_migration_parity.rs`.
pub static TMP117_KIT: LazyLock<DeclarativeI2cKit> = LazyLock::new(|| {
    DeclarativeI2cKit::from_yaml(
        labwired_config::embedded_device_yaml("tmp117").expect("tmp117 descriptor is embedded"),
    )
    .expect("tmp117.yaml is a valid declarative i2c descriptor")
});

/// Maxim DS3231 real-time clock (declarative `ds3231.yaml`).
///
/// Migrated from the hand-written [`super::ds3231::Ds3231`], which is DELETED
/// rather than kept as an oracle; `tests/ds3231_migration_parity.rs` holds the
/// transcript it produced and names each deliberate difference — the seven time
/// registers are now ONE settable instant (`calendar:`), the temperature word
/// carries its real quarter-degrees, and the alarm registers accept a write.
pub static DS3231_KIT: LazyLock<DeclarativeI2cKit> = LazyLock::new(|| {
    DeclarativeI2cKit::from_yaml(
        labwired_config::embedded_device_yaml("ds3231").expect("ds3231 descriptor is embedded"),
    )
    .expect("ds3231.yaml is a valid declarative i2c descriptor")
});

/// Analog Devices ADXL345 accelerometer on I²C (declarative `adxl345.yaml`).
///
/// Migrated from the hand-written [`super::adxl345::Adxl345`], which is DELETED
/// rather than kept as an oracle; `tests/adxl345_migration_parity.rs` holds the
/// transcript it produced. The SPI variant of the same silicon is
/// [`super::declarative_spi::ADXL345_KIT`] (`adxl345_spi.yaml`).
pub static ADXL345_I2C_KIT: LazyLock<DeclarativeI2cKit> = LazyLock::new(|| {
    DeclarativeI2cKit::from_yaml(
        labwired_config::embedded_device_yaml("adxl345").expect("adxl345 descriptor is embedded"),
    )
    .expect("adxl345.yaml is a valid declarative i2c descriptor")
});

/// InvenSense MPU-6050 6-axis IMU (declarative `mpu6050.yaml`).
///
/// Migrated from the hand-written [`super::mpu6050::Mpu6050`], which is DELETED
/// rather than kept as an oracle: keeping it would mean keeping an oracle that
/// asserts its own bug. That model addressed the measurement block as
/// `(reg - 0x3B) / 2`, so it had no TEMP_OUT and every gyro axis sat one
/// register pair below its datasheet address — six of the fourteen bytes every
/// driver burst-reads. `tests/mpu6050_migration_parity.rs` holds the transcript
/// over the registers it got right and pins the fix for the rest.
pub static MPU6050_KIT: LazyLock<DeclarativeI2cKit> = LazyLock::new(|| {
    DeclarativeI2cKit::from_yaml(
        labwired_config::embedded_device_yaml("mpu6050").expect("mpu6050 descriptor is embedded"),
    )
    .expect("mpu6050.yaml is a valid declarative i2c descriptor")
});

/// TI INA219 current / bus-voltage monitor (declarative `ina219.yaml`). The
/// first descriptor to use `behavior.derived`: its POWER register is the
/// product of two stimulus channels. Migrated from a hand-written model whose
/// bus voltage TRUNCATED to the 4 mV LSB and whose POWER truncated an
/// intermediate to whole milliwatts; see `tests/ina219_migration_parity.rs`.
pub static INA219_KIT: LazyLock<DeclarativeI2cKit> = LazyLock::new(|| {
    DeclarativeI2cKit::from_yaml(
        labwired_config::embedded_device_yaml("ina219").expect("ina219 descriptor is embedded"),
    )
    .expect("ina219.yaml is a valid declarative i2c descriptor")
});

/// TI ADS1115 16-bit ADC (declarative `ads1115.yaml`) — the `source_from`
/// multiplexer: CONVERSION reports whichever input CONFIG's MUX bits select, at
/// the full scale its PGA bits select. Migrated from a hand-written model that
/// answered all four differential pairs with AIN0; see
/// `tests/ads1115_migration_parity.rs`.
pub static ADS1115_KIT: LazyLock<DeclarativeI2cKit> = LazyLock::new(|| {
    DeclarativeI2cKit::from_yaml(
        labwired_config::embedded_device_yaml("ads1115").expect("ads1115 descriptor is embedded"),
    )
    .expect("ads1115.yaml is a valid declarative i2c descriptor")
});

/// NXP MMA8451Q accelerometer (declarative `mma8451q.yaml`) — the
/// left-justified 14-bit field with a per-field `scale_from`, and the inverted
/// `zero_unless` standby gate. Migrated from a hand-written model that wrapped
/// full positive scale to full NEGATIVE scale; see
/// `tests/mma8451q_migration_parity.rs`.
pub static MMA8451Q_KIT: LazyLock<DeclarativeI2cKit> = LazyLock::new(|| {
    DeclarativeI2cKit::from_yaml(
        labwired_config::embedded_device_yaml("mma8451q").expect("mma8451q descriptor is embedded"),
    )
    .expect("mma8451q.yaml is a valid declarative i2c descriptor")
});

/// NXP FXOS8700CQ 6-axis sensor (declarative `fxos8700.yaml`) — the
/// `auto_increment_map` hybrid jump (0x06 → 0x33). Migrated from a hand-written
/// model that generated motion without an input stimulus. See
/// `tests/fxos8700_migration_parity.rs`.
pub static FXOS8700_KIT: LazyLock<DeclarativeI2cKit> = LazyLock::new(|| {
    DeclarativeI2cKit::from_yaml(
        labwired_config::embedded_device_yaml("fxos8700").expect("fxos8700 descriptor is embedded"),
    )
    .expect("fxos8700.yaml is a valid declarative i2c descriptor")
});

/// ST LSM303AGR accelerometer half (declarative `lsm303agr_accel.yaml`), the
/// micro:bit V2 motion sensor. Declarative from the start.
pub static LSM303AGR_ACCEL_KIT: LazyLock<DeclarativeI2cKit> = LazyLock::new(|| {
    DeclarativeI2cKit::from_yaml(
        labwired_config::embedded_device_yaml("lsm303agr_accel")
            .expect("lsm303agr_accel descriptor is embedded"),
    )
    .expect("lsm303agr_accel.yaml is a valid declarative i2c descriptor")
});

/// ST LSM303AGR magnetometer half (declarative `lsm303agr_mag.yaml`).
pub static LSM303AGR_MAG_KIT: LazyLock<DeclarativeI2cKit> = LazyLock::new(|| {
    DeclarativeI2cKit::from_yaml(
        labwired_config::embedded_device_yaml("lsm303agr_mag")
            .expect("lsm303agr_mag descriptor is embedded"),
    )
    .expect("lsm303agr_mag.yaml is a valid declarative i2c descriptor")
});

/// Melexis MLX90614 IR thermometer (declarative `mlx90614.yaml`) — the SMBus
/// command device: a little-endian response word and a PEC over the whole
/// addressed transaction. Migrated from a hand-written model that answered
/// every command byte with a temperature; see
/// `tests/mlx90614_migration_parity.rs`.
pub static MLX90614_KIT: LazyLock<DeclarativeI2cKit> = LazyLock::new(|| {
    DeclarativeI2cKit::from_yaml(
        labwired_config::embedded_device_yaml("mlx90614").expect("mlx90614 descriptor is embedded"),
    )
    .expect("mlx90614.yaml is a valid declarative i2c descriptor")
});

#[cfg(test)]
mod tests {
    use super::*;
    /// Independent reference implementation of the Sensirion read-buffer
    /// framing (`[hi, lo, crc]` per 16-bit word, CRC-8 poly 0x31 / init 0xFF),
    /// written from the datasheet rather than from the engine so a shared bug
    /// cannot cancel out. The engine's generic `crc8(data, poly, init)` must
    /// reproduce it byte for byte.
    fn sensirion_crc8(data: &[u8]) -> u8 {
        let mut crc = 0xFFu8;
        for &byte in data {
            crc ^= byte;
            for _ in 0..8 {
                crc = if crc & 0x80 != 0 {
                    (crc << 1) ^ 0x31
                } else {
                    crc << 1
                };
            }
        }
        crc
    }

    fn encode_words(words: &[u16]) -> Vec<u8> {
        let mut out = Vec::with_capacity(words.len() * 3);
        for &w in words {
            let (hi, lo) = ((w >> 8) as u8, (w & 0xFF) as u8);
            out.extend_from_slice(&[hi, lo, sensirion_crc8(&[hi, lo])]);
        }
        out
    }

    #[test]
    fn generic_crc8_matches_the_sensirion_reference_vector() {
        // Datasheet vector: CRC of {0xBE, 0xEF} under poly 0x31 / init 0xFF.
        assert_eq!(sensirion_crc8(&[0xBE, 0xEF]), 0x92);
        assert_eq!(crc8(&[0xBE, 0xEF], 0x31, 0xFF), 0x92);
    }

    /// Register-mode fixture: a fictional light + temperature sensor exercising
    /// LE + BE words, an rw config register, source+encode, and scale_from.
    const REGISTER_FIXTURE: &str = include_str!("declarative_i2c_fixture.yaml");

    /// Command-mode fixture (inline): a Sensirion-shaped device. Kept inline
    /// because a descriptor YAML is exactly one device (register XOR command),
    /// and the on-disk fixture demonstrates the register schema.
    const COMMAND_FIXTURE: &str = r#"
type: test_i2c_command_fixture
behavior:
  primitive: i2c_device
  i2c:
    default_address: 0x62
    crc8: { poly: 0x31, init: 0xFF }
    commands:
      - name: start_periodic
        code: 0x21B1
      - name: get_data_ready
        code: 0xE4B8
        response:
          - { const: 0x8006 }
      - name: read_measurement
        code: 0xEC05
        response:
          - { source: co2, width: 2 }
          - { source: temperature, width: 2, encode: { scale: 372.771428, offset: 16776.75 } }
      - name: set_offset
        code: 0x241D
        params_words: 1
      - name: measure_single_shot
        code: 0x219D
        delay_us: 5000
        response:
          - { source: co2, width: 2 }
metadata:
  inputs:
    - { key: co2, label: "CO2", unit: ppm, min: 0, max: 40000, default: 450 }
    - { key: temperature, label: "Temperature", unit: "°C", min: -45, max: 130, default: 22 }
"#;

    /// Single-byte-opcode command fixture (inline): a BH1750-shaped device.
    /// `code_width: 1`, no CRC, one 16-bit BE response word, plus write-only
    /// power/reset opcodes that queue no response.
    const CODE_WIDTH_1_FIXTURE: &str = r#"
type: test_i2c_code_width_1_fixture
behavior:
  primitive: i2c_device
  i2c:
    default_address: 0x23
    code_width: 1
    commands:
      - name: power_on
        code: 0x01
      - name: reset
        code: 0x07
      - name: cont_hres
        code: 0x10
        response:
          - { source: lux, width: 2, encode: { scale: 1.2 } }
metadata:
  inputs:
    - { key: lux, label: "Illuminance", unit: lx, min: 0, max: 100000, default: 600 }
"#;

    const EXACT_FAULT_FIXTURE: &str = r#"
type: exact_fault
metadata:
  inputs:
    - {key: denominator, label: Denominator, unit: count, min: 0, max: 10, default: 2}
behavior:
  primitive: i2c_device
  derived:
    - {name: quotient, integer: {of: '10 / denominator'}}
  i2c:
    default_address: 0x10
    unmapped_byte: 0xA5
    registers:
      - {name: VALUE, addr: 0, width: 1, endian: be, access: r, source: quotient}
"#;

    #[test]
    fn exact_fault_default_is_rejected() {
        assert!(GenericI2cDevice::from_yaml(
            &EXACT_FAULT_FIXTURE.replace("default: 2", "default: 0"),
            0
        )
        .is_err());
    }

    #[test]
    fn exact_fault_input_rejected_without_mutation() {
        let mut d = GenericI2cDevice::from_yaml(EXACT_FAULT_FIXTURE, 0).unwrap();
        assert!(d.set_input("denominator", 0.0).is_err());
        assert_eq!(d.input_value("denominator"), Some(2.0));
        assert_eq!(read_reg(&mut d, 0, 1), vec![5]);
        d.set_input("denominator", 5.0).unwrap();
        assert_eq!(read_reg(&mut d, 0, 1), vec![2]);
    }

    #[test]
    fn exact_fault_read_returns_open_bus_and_recovers() {
        let mut d = GenericI2cDevice::from_yaml(EXACT_FAULT_FIXTURE, 0).unwrap();
        d.slots.insert("denominator".into(), 0.0);
        assert_eq!(read_reg(&mut d, 0, 1), vec![0xA5]);
        assert!(d.evaluation_fault().unwrap().contains("quotient"));
        d.slots.insert("denominator".into(), 2.0);
        assert_eq!(read_reg(&mut d, 0, 1), vec![5]);
        assert!(d.evaluation_fault().is_none());
    }

    #[test]
    fn exact_fault_observed_bias_uses_open_bus() {
        let yaml = EXACT_FAULT_FIXTURE.replace("default: 2}", "default: 2, bias: -2}");
        let mut d = GenericI2cDevice::from_yaml(&yaml, 0).unwrap();
        assert_eq!(read_reg(&mut d, 0, 1), vec![0xA5]);
        d.set_input("denominator", 4.0).unwrap();
        assert_eq!(read_reg(&mut d, 0, 1), vec![5]);
    }

    #[test]
    fn exact_fault_auto_increment_response_uses_open_bus() {
        let yaml = EXACT_FAULT_FIXTURE.replace(
            "unmapped_byte: 0xA5",
            "unmapped_byte: 0xA5\n    auto_increment: true",
        );
        let mut d = GenericI2cDevice::from_yaml(&yaml, 0).unwrap();
        d.slots.insert("denominator".into(), 0.0);
        assert_eq!(read_reg(&mut d, 0, 2), vec![0xA5, 0xA5]);
        d.slots.insert("denominator".into(), 2.0);
        assert_eq!(read_reg(&mut d, 0, 1), vec![5]);
    }

    #[test]
    fn exact_fault_command_response_uses_open_bus() {
        let yaml = EXACT_FAULT_FIXTURE.replace("    registers:\n      - {name: VALUE, addr: 0, width: 1, endian: be, access: r, source: quotient}", "    code_width: 1\n    commands:\n      - {name: VALUE, code: 1, response: [{source: quotient, width: 1}]}");
        let mut d = GenericI2cDevice::from_yaml(&yaml, 0).unwrap();
        d.slots.insert("denominator".into(), 0.0);
        send_byte_cmd(&mut d, 1);
        assert_eq!(d.read(), 0xA5);
        d.slots.insert("denominator".into(), 2.0);
        send_byte_cmd(&mut d, 1);
        assert_eq!(d.read(), 5);
    }

    #[test]
    fn exact_fault_failed_word_does_not_complete_measurement() {
        let yaml = EXACT_FAULT_FIXTURE.replace("width: 1", "width: 2")
            + "    updates:\n      - trigger: {read_complete: {pointer: 0}}\n        action: {add_wrap: {add: 1, max: 10, reset: 0}}\n";
        let mut d = GenericI2cDevice::from_yaml(&yaml, 0).unwrap();
        d.slots.insert("denominator".into(), 0.0);
        assert_eq!(read_reg(&mut d, 0, 2), vec![0xA5, 0xA5]);
        assert_eq!(d.reg_values.get("VALUE"), Some(&0));
    }

    #[test]
    fn exact_fault_latched_word_survives_successful_inspection() {
        let yaml = EXACT_FAULT_FIXTURE.replace("width: 1", "width: 2")
            .replace("default: 2}", "default: 2, bias: -2}")
            + "    updates:\n      - trigger: {read_complete: {pointer: 0}}\n        action: {add_wrap: {add: 1, max: 10, reset: 0}}\n";
        let mut d = GenericI2cDevice::from_yaml(&yaml, 0).unwrap();
        d.start();
        d.write(0);
        d.start();
        assert_eq!(d.read(), 0xA5);
        assert_eq!(d.register_word("VALUE"), Some(5));
        assert!(d.evaluation_fault().is_none());
        assert_eq!(d.read(), 0xA5);
        assert_eq!(d.reg_values.get("VALUE"), Some(&0));
        assert_eq!(d.read(), 0xA5, "failed response stays open bus past width");
        d.set_input("denominator", 4.0).unwrap();
        assert_eq!(read_reg(&mut d, 0, 2), vec![0, 5]);
        assert_eq!(d.reg_values.get("VALUE"), Some(&1));
    }

    #[test]
    fn exact_fault_command_response_survives_successful_inspection() {
        let yaml = EXACT_FAULT_FIXTURE.replace("default: 2}", "default: 2, bias: -2}")
            .replace("    registers:\n      - {name: VALUE, addr: 0, width: 1, endian: be, access: r, source: quotient}", "    code_width: 1\n    commands:\n      - {name: VALUE, code: 1, response: [{source: quotient, width: 1}]}");
        let mut d = GenericI2cDevice::from_yaml(&yaml, 0).unwrap();
        send_byte_cmd(&mut d, 1);
        // Inspection records recovery independently of the queued response.
        d.record_evaluation(&Ok(()));
        assert_eq!(d.read(), 0xA5);
        d.set_input("denominator", 4.0).unwrap();
        send_byte_cmd(&mut d, 1);
        assert_eq!(d.read(), 5);
    }

    fn reg_dev() -> GenericI2cDevice {
        GenericI2cDevice::from_yaml(REGISTER_FIXTURE, 0).unwrap()
    }
    fn cmd_dev() -> GenericI2cDevice {
        GenericI2cDevice::from_yaml(COMMAND_FIXTURE, 0).unwrap()
    }
    fn cw1_dev() -> GenericI2cDevice {
        GenericI2cDevice::from_yaml(CODE_WIDTH_1_FIXTURE, 0).unwrap()
    }

    /// Send a single-byte opcode.
    fn send_byte_cmd(d: &mut GenericI2cDevice, code: u8) {
        d.start();
        d.write(code);
    }

    /// Point at `reg` and read `width` bytes.
    fn read_reg(d: &mut GenericI2cDevice, reg: u8, width: usize) -> Vec<u8> {
        d.start();
        d.write(reg);
        d.start(); // repeated START into the read phase
        (0..width).map(|_| d.read()).collect()
    }

    /// Two fixed words. The values are the Arduino-matrix INA219 oracle so a
    /// failure here is recognisable as that cell, but the bug is the latch,
    /// not the part.
    const TWO_WORD_FIXTURE: &str = r#"
type: two_word_latch_fixture
behavior:
  primitive: i2c_device
  i2c:
    default_address: 0x40
    registers:
      - { name: A, addr: 0x00, width: 2, endian: be, access: r, reset: 0x399F }
      - { name: B, addr: 0x02, width: 2, endian: be, access: r, reset: 0x19CA }
"#;

    /// AVR TWI never calls `start()`. Classic ESP32 can `stop()` between the
    /// pointer write and the next read without a fresh `start()`. Either shape
    /// used to keep the previous word latched and answer `0xFF` past its end.
    #[test]
    fn a_new_pointer_relatches_when_the_master_skips_start() {
        let mut d = GenericI2cDevice::from_yaml(TWO_WORD_FIXTURE, 0x40).unwrap();
        d.write(0x00);
        d.stop();
        assert_eq!(
            (0..2).map(|_| d.read()).collect::<Vec<_>>(),
            vec![0x39, 0x9F]
        );
        d.stop();
        d.write(0x02);
        d.stop();
        assert_eq!(
            (0..2).map(|_| d.read()).collect::<Vec<_>>(),
            vec![0x19, 0xCA]
        );
    }

    fn send_cmd(d: &mut GenericI2cDevice, code: u16) {
        d.start();
        d.write((code >> 8) as u8);
        d.write((code & 0xFF) as u8);
    }

    fn read_bytes(d: &mut GenericI2cDevice, n: usize) -> Vec<u8> {
        d.start();
        (0..n).map(|_| d.read()).collect()
    }

    // ── addresses / mode ───────────────────────────────────────────────────

    #[test]
    fn register_fixture_defaults_to_declared_address() {
        assert_eq!(reg_dev().address(), 0x40);
    }

    #[test]
    fn command_fixture_defaults_to_declared_address() {
        assert_eq!(cmd_dev().address(), 0x62);
    }

    #[test]
    fn explicit_address_overrides_default() {
        let d = GenericI2cDevice::from_yaml(REGISTER_FIXTURE, 0x55).unwrap();
        assert_eq!(d.address(), 0x55);
    }

    // ── register mode: streaming reads LE and BE ───────────────────────────

    #[test]
    fn light_register_reads_little_endian() {
        // LIGHT (0x01) sources `lux` (default 450), gain 1× ⇒ 450 counts, LE.
        let mut d = reg_dev();
        let b = read_reg(&mut d, 0x01, 2);
        let word = (b[0] as u16) | ((b[1] as u16) << 8); // LE decode
        assert_eq!(word, 450, "LE low byte first: {b:02x?}");
        assert_eq!(b, vec![0xC2, 0x01]);
    }

    #[test]
    fn temp_register_reads_big_endian() {
        // TEMP (0x02) sources `temperature` (default 22) with scale 100 ⇒ 2200
        // centi-°C, big-endian.
        let mut d = reg_dev();
        let b = read_reg(&mut d, 0x02, 2);
        let word = ((b[0] as u16) << 8) | b[1] as u16; // BE decode
        assert_eq!(word, 2200, "BE high byte first: {b:02x?}");
        assert_eq!(b, vec![0x08, 0x98]);
    }

    // ── register mode: rw write accumulation + read-back ────────────────────

    #[test]
    fn rw_config_register_accumulates_and_reads_back() {
        let mut d = reg_dev();
        // Write CONFIG (0x00) = 0x0002 little-endian (low, high).
        d.start();
        d.write(0x00);
        d.write(0x02);
        d.write(0x00);
        d.stop();
        let b = read_reg(&mut d, 0x00, 2);
        let word = (b[0] as u16) | ((b[1] as u16) << 8);
        assert_eq!(word, 0x0002, "rw register round-trips its written value");
    }

    // ── register mode: scale_from bit-field scaling ─────────────────────────

    #[test]
    fn scale_from_field_selects_light_gain() {
        let mut d = reg_dev();
        // Default gain field 0 ⇒ ×1 ⇒ 450 counts.
        let base = {
            let b = read_reg(&mut d, 0x01, 2);
            (b[0] as u16) | ((b[1] as u16) << 8)
        };
        assert_eq!(base, 450);
        // Program CONFIG gain field = 2 (bits [1:0]) ⇒ ×4 ⇒ 1800 counts.
        d.start();
        d.write(0x00);
        d.write(0x02);
        d.write(0x00);
        d.stop();
        let scaled = {
            let b = read_reg(&mut d, 0x01, 2);
            (b[0] as u16) | ((b[1] as u16) << 8)
        };
        assert_eq!(scaled, 1800, "gain field 2 ⇒ ×4 scale");
    }

    // ── register mode: set_input round-trip ────────────────────────────────

    #[test]
    fn set_input_drives_the_light_register() {
        let mut d = reg_dev();
        d.set_input("lux", 1000.0).unwrap();
        let b = read_reg(&mut d, 0x01, 2);
        let word = (b[0] as u16) | ((b[1] as u16) << 8);
        assert_eq!(word, 1000);
    }

    #[test]
    fn out_of_range_and_unknown_channels_are_rejected() {
        let mut d = reg_dev();
        assert!(d.set_input("lux", -1.0).is_err());
        assert!(d.set_input("nope", 1.0).is_err());
    }

    #[test]
    fn unknown_register_reads_a_zero_word() {
        let mut d = reg_dev();
        let b = read_reg(&mut d, 0x7E, 2);
        assert_eq!(b, vec![0x00, 0x00]);
    }

    // ── command mode: dispatch + CRC-8 exactly matches sensirion ────────────

    #[test]
    fn read_measurement_crc_matches_sensirion_encode_words() {
        let mut d = cmd_dev();
        send_cmd(&mut d, 0xEC05);
        let bytes = read_bytes(&mut d, 6);
        // co2 = 450, temperature word = round(22*372.771428 + 16776.75) = 24978.
        let expected = encode_words(&[450, 24978]);
        assert_eq!(bytes, expected, "byte-exact with sensirion framing");
        for chunk in bytes.chunks(3) {
            assert_eq!(chunk[2], sensirion_crc8(&chunk[..2]));
        }
    }

    #[test]
    fn const_response_word_is_served() {
        let mut d = cmd_dev();
        send_cmd(&mut d, 0xE4B8); // get_data_ready
        let b = read_bytes(&mut d, 3);
        assert_eq!(b, vec![0x80, 0x06, sensirion_crc8(&[0x80, 0x06])]);
    }

    #[test]
    fn command_source_reflects_set_input() {
        let mut d = cmd_dev();
        d.set_input("co2", 1400.0).unwrap();
        send_cmd(&mut d, 0xEC05);
        let b = read_bytes(&mut d, 3);
        assert_eq!(((b[0] as u16) << 8) | b[1] as u16, 1400);
    }

    #[test]
    fn write_only_command_queues_no_response() {
        let mut d = cmd_dev();
        send_cmd(&mut d, 0x21B1); // start_periodic, no response
        let b = read_bytes(&mut d, 3);
        assert!(b.iter().all(|&x| x == 0xFF), "no response bytes: {b:02x?}");
    }

    #[test]
    fn unknown_command_queues_no_response() {
        let mut d = cmd_dev();
        send_cmd(&mut d, 0xDEAD);
        let b = read_bytes(&mut d, 3);
        assert!(b.iter().all(|&x| x == 0xFF));
    }

    // ── command mode: params_words accepted and ignored ────────────────────

    #[test]
    fn params_words_are_accepted_and_ignored() {
        let mut d = cmd_dev();
        // set_offset takes 1 parameter word: code then [hi, lo, crc].
        d.start();
        d.write(0x24);
        d.write(0x1D);
        d.write(0x01); // param hi
        d.write(0x2C); // param lo
        d.write(sensirion_crc8(&[0x01, 0x2C])); // param crc
        d.stop();
        // No response queued, and a later command still works.
        let ignored = read_bytes(&mut d, 3);
        assert!(ignored.iter().all(|&x| x == 0xFF));
        send_cmd(&mut d, 0xEC05);
        let b = read_bytes(&mut d, 3);
        assert_eq!(((b[0] as u16) << 8) | b[1] as u16, 450);
    }

    // ── command mode: single-byte opcode dispatch (code_width: 1) ──────────

    #[test]
    fn code_width_1_dispatches_on_first_byte() {
        // cont_hres (0x10) sources lux (default 600) with the datasheet
        // counts-per-lux factor 1.2 ⇒ round(600 * 1.2) = 720, big-endian, no CRC.
        let mut d = cw1_dev();
        assert_eq!(d.address(), 0x23);
        send_byte_cmd(&mut d, 0x10);
        let b = read_bytes(&mut d, 2);
        assert_eq!(
            ((b[0] as u16) << 8) | b[1] as u16,
            720,
            "BE raw = lux * 1.2"
        );
        assert_eq!(b, vec![0x02, 0xD0]);
    }

    #[test]
    fn code_width_1_source_reflects_set_input() {
        let mut d = cw1_dev();
        d.set_input("lux", 1200.0).unwrap();
        send_byte_cmd(&mut d, 0x10);
        let b = read_bytes(&mut d, 2);
        assert_eq!(((b[0] as u16) << 8) | b[1] as u16, 1440);
    }

    #[test]
    fn code_width_1_write_only_opcode_queues_no_response() {
        let mut d = cw1_dev();
        send_byte_cmd(&mut d, 0x01); // power_on, no response
        let b = read_bytes(&mut d, 2);
        assert!(b.iter().all(|&x| x == 0xFF), "no response bytes: {b:02x?}");
    }

    #[test]
    fn code_width_1_unknown_opcode_queues_no_response() {
        let mut d = cw1_dev();
        send_byte_cmd(&mut d, 0xAB);
        let b = read_bytes(&mut d, 2);
        assert!(b.iter().all(|&x| x == 0xFF));
    }

    #[test]
    fn code_width_defaults_to_two() {
        // The command fixture omits code_width ⇒ 16-bit opcode dispatch, so a
        // single written byte must NOT dispatch.
        let mut d = cmd_dev();
        d.start();
        d.write(0xE4); // first byte of get_data_ready (0xE4B8)
        let early = read_bytes(&mut d, 3);
        assert!(early.iter().all(|&x| x == 0xFF), "no dispatch on 1 byte");
    }

    #[test]
    fn invalid_code_width_is_rejected() {
        let yaml = r#"
type: bad_code_width
behavior:
  primitive: i2c_device
  i2c:
    default_address: 0x10
    code_width: 3
    commands:
      - { name: c, code: 0x01 }
"#;
        assert!(GenericI2cDevice::from_yaml(yaml, 0).is_err());
    }

    // ── command mode: delay_us data-ready gating ───────────────────────────

    #[test]
    fn delay_us_gates_response_until_time_elapses() {
        let mut d = cmd_dev();
        send_cmd(&mut d, 0x219D); // measure_single_shot, delay 5000 µs
                                  // Before the delay elapses: not ready ⇒ 0xFF.
        let early = read_bytes(&mut d, 3);
        assert!(
            early.iter().all(|&x| x == 0xFF),
            "not ready yet: {early:02x?}"
        );
        // Advance short of the deadline: still not ready.
        d.advance_time_us(4999);
        let still = read_bytes(&mut d, 3);
        assert!(still.iter().all(|&x| x == 0xFF));
        // Cross the deadline: the response materialises.
        d.advance_time_us(1);
        let ready = read_bytes(&mut d, 3);
        assert_eq!(((ready[0] as u16) << 8) | ready[1] as u16, 450);
        assert_eq!(ready[2], sensirion_crc8(&ready[..2]));
    }

    // ── the generic crc8 helper matches the sensirion one ──────────────────

    #[test]
    fn generic_crc8_matches_sensirion_with_default_params() {
        for data in [&[0xBE, 0xEF][..], &[0x01, 0xC2][..], &[0x80, 0x06][..]] {
            assert_eq!(crc8(data, 0x31, 0xFF), sensirion_crc8(data));
        }
    }

    // ── spec validation ────────────────────────────────────────────────────

    #[test]
    fn a_device_declaring_both_shapes_is_rejected() {
        let yaml = r#"
type: bad
behavior:
  primitive: i2c_device
  i2c:
    default_address: 0x10
    registers:
      - { name: A, addr: 0, width: 2, endian: le, access: r }
    commands:
      - { name: c, code: 0x0001 }
"#;
        assert!(GenericI2cDevice::from_yaml(yaml, 0).is_err());
    }

    // ── data_ready: write-triggered, time-gated status bits ────────────────
    //
    // Driven against the SHIPPING VCNL4010 descriptor rather than a fixture, so
    // these assert the real part's datasheet numbers (COMMAND 0x80, prox_od
    // 0x08 → prox_data_rdy 0x20 after 570 µs, als_od 0x10 → als_data_rdy 0x40
    // after 100 ms, cleared by a read of the matching result register).

    const COMMAND: u8 = 0x80;
    const PROX_DATA: u8 = 0x87;
    const AMBI_DATA: u8 = 0x85;
    const PROX_RDY: u8 = 0x20;
    const ALS_RDY: u8 = 0x40;

    fn vcnl() -> GenericI2cDevice {
        GenericI2cDevice::from_yaml(
            labwired_config::embedded_device_yaml("vcnl4010").expect("embedded"),
            0,
        )
        .expect("vcnl4010.yaml is a valid descriptor")
    }

    /// A VCNL4010 on a bus WITH an honest µs source: one non-zero advance is
    /// what proves the source exists, so nudge the clock before the script.
    fn vcnl_timed() -> GenericI2cDevice {
        let mut d = vcnl();
        d.advance_time_us(1);
        d
    }

    fn write8(d: &mut GenericI2cDevice, reg: u8, value: u8) {
        d.start();
        d.write(reg);
        d.write(value);
        d.stop();
    }

    fn read8(d: &mut GenericI2cDevice, reg: u8) -> u8 {
        read_reg(d, reg, 1)[0]
    }

    #[test]
    fn ready_bit_is_clear_until_the_conversion_time_elapses() {
        let mut d = vcnl_timed();
        assert_eq!(
            read8(&mut d, COMMAND) & PROX_RDY,
            0,
            "nothing has been measured yet, so no result is available"
        );
        write8(&mut d, COMMAND, 0x08); // prox_od
        assert_eq!(read8(&mut d, COMMAND) & PROX_RDY, 0, "conversion in flight");
        d.advance_time_us(569);
        assert_eq!(
            read8(&mut d, COMMAND) & PROX_RDY,
            0,
            "one µs short of the 570 µs conversion time"
        );
        d.advance_time_us(1);
        assert_eq!(
            read8(&mut d, COMMAND) & PROX_RDY,
            PROX_RDY,
            "the conversion time has elapsed: the result is available"
        );
    }

    #[test]
    fn reading_the_result_clears_the_ready_bit() {
        let mut d = vcnl_timed();
        write8(&mut d, COMMAND, 0x08);
        d.advance_time_us(570);
        assert_eq!(read8(&mut d, COMMAND) & PROX_RDY, PROX_RDY);
        // Datasheet: "this bit will be reset when one of the corresponding
        // result registers (reg #7, reg #8) is read".
        let counts = read_reg(&mut d, PROX_DATA, 2);
        assert_eq!(counts, vec![0x07, 0xD0], "default 2000 counts, big-endian");
        assert_eq!(
            read8(&mut d, COMMAND) & PROX_RDY,
            0,
            "the result was consumed, so a fresh conversion is under way"
        );
        // prox_od is still set, so the next conversion re-arms rather than the
        // part going idle — a polling sketch keeps getting fresh readings.
        d.advance_time_us(570);
        assert_eq!(read8(&mut d, COMMAND) & PROX_RDY, PROX_RDY);
    }

    #[test]
    fn firmware_cannot_forge_or_clear_a_ready_bit() {
        let mut d = vcnl_timed();
        // Write every bit: only the low five (write_mask 0x1F) may land, so the
        // data-ready flags stay clear and config_lock stays set.
        write8(&mut d, COMMAND, 0xFF);
        assert_eq!(
            read8(&mut d, COMMAND) & (PROX_RDY | ALS_RDY),
            0,
            "a firmware write must never forge readiness"
        );
        assert_eq!(read8(&mut d, COMMAND) & 0x80, 0x80, "config_lock reads 1");
        assert_eq!(read8(&mut d, COMMAND) & 0x1F, 0x1F, "the enables did land");
        // Once a conversion completes, a write cannot clear the flag either.
        d.advance_time_us(570);
        assert_eq!(read8(&mut d, COMMAND) & PROX_RDY, PROX_RDY);
        write8(&mut d, COMMAND, 0x00);
        assert_eq!(
            read8(&mut d, COMMAND) & PROX_RDY,
            PROX_RDY,
            "only a result read clears it"
        );
    }

    #[test]
    fn ambient_and_proximity_convert_independently() {
        let mut d = vcnl_timed();
        write8(&mut d, COMMAND, 0x18); // als_od | prox_od together
        d.advance_time_us(570);
        let cmd = read8(&mut d, COMMAND);
        assert_eq!(cmd & PROX_RDY, PROX_RDY, "proximity takes 570 µs");
        assert_eq!(cmd & ALS_RDY, 0, "ambient needs the full 100 ms frame");
        d.advance_time_us(100_000 - 570);
        assert_eq!(read8(&mut d, COMMAND) & ALS_RDY, ALS_RDY);
        // Clearing one leaves the other alone.
        read_reg(&mut d, AMBI_DATA, 2);
        let cmd = read8(&mut d, COMMAND);
        assert_eq!(cmd & ALS_RDY, 0, "the ambient result was consumed");
        assert_eq!(cmd & PROX_RDY, PROX_RDY, "the proximity result was not");
    }

    /// The bug this primitive exists to catch: firmware that starts a
    /// conversion and reads the result without waiting for the ready flag.
    /// The twin must report the flag clear, exactly as silicon would.
    #[test]
    fn a_missing_data_ready_poll_is_visible() {
        let mut d = vcnl_timed();
        d.set_input("proximity", 31_000.0).unwrap();
        write8(&mut d, COMMAND, 0x08);
        assert_eq!(
            read8(&mut d, COMMAND) & PROX_RDY,
            0,
            "firmware skipping the poll reads a result that is not ready"
        );
    }

    /// Holdout families (STM32, ESP32-classic, nRF52) never advance the clock,
    /// and the flags must degrade to always-set there — the same always-ready
    /// constant this part modelled before the primitive existed. Anything else
    /// would hang correct firmware inside a vendor poll loop.
    #[test]
    fn without_a_time_source_the_flags_read_always_ready() {
        let mut d = vcnl(); // no advance_time_us — no honest µs source
        assert_eq!(
            read8(&mut d, COMMAND),
            0xE0,
            "config_lock + both ready bits"
        );
        write8(&mut d, COMMAND, 0x08);
        assert_eq!(read8(&mut d, COMMAND), 0xE8, "…plus the enable that landed");
        read_reg(&mut d, PROX_DATA, 2);
        assert_eq!(
            read8(&mut d, COMMAND) & PROX_RDY,
            PROX_RDY,
            "a result read cannot un-ready a device with no clock to wait on"
        );
    }

    #[test]
    fn a_zero_length_advance_does_not_claim_a_time_source() {
        // The central drive runs every scheduler slice and often hands over 0 µs;
        // that proves nothing about whether the chip has an absolute counter.
        let mut d = vcnl();
        d.advance_time_us(0);
        assert_eq!(read8(&mut d, COMMAND), 0xE0);
    }

    // ── data_ready: spec validation ────────────────────────────────────────

    /// A `data_ready` rule with a mistake would silently never fire, which is
    /// the one failure mode that hangs firmware inside a vendor poll loop, so
    /// each is rejected at construction instead.
    #[test]
    fn malformed_data_ready_rules_are_rejected() {
        let build = |rule: &str, regs: &str| {
            let yaml = format!(
                "type: dr_bad\nbehavior:\n  primitive: i2c_device\n  i2c:\n    \
                 default_address: 0x10\n    registers:\n{regs}    data_ready:\n{rule}"
            );
            GenericI2cDevice::from_yaml(&yaml, 0)
        };
        const GOOD_REGS: &str = "      - { name: CMD, addr: 0x00, width: 1, endian: be, access: rw, write_mask: 0x0F }\n      - { name: OUT, addr: 0x01, width: 2, endian: be, access: r }\n";
        const GOOD_RULE: &str = "      - { name: m, start_register: CMD, start_mask: 0x01, ready_register: CMD, ready_mask: 0x10, conversion_us: 100, clear_on_read: [OUT] }\n";
        assert!(build(GOOD_RULE, GOOD_REGS).is_ok(), "the baseline is valid");

        // A register name that does not exist — in any of the three roles.
        for rule in [
            "      - { name: m, start_register: NOPE, start_mask: 0x01, ready_register: CMD, ready_mask: 0x10, conversion_us: 100 }\n",
            "      - { name: m, start_register: CMD, start_mask: 0x01, ready_register: NOPE, ready_mask: 0x10, conversion_us: 100 }\n",
            "      - { name: m, start_register: CMD, start_mask: 0x01, ready_register: CMD, ready_mask: 0x10, conversion_us: 100, clear_on_read: [NOPE] }\n",
        ] {
            assert!(build(rule, GOOD_REGS).is_err(), "unknown register: {rule}");
        }
        // An empty mask could never fire.
        assert!(build(
            "      - { name: m, start_register: CMD, start_mask: 0x00, ready_register: CMD, ready_mask: 0x10, conversion_us: 100 }\n",
            GOOD_REGS
        )
        .is_err());
        // A start bit firmware cannot reach (outside write_mask), and a
        // read-only start register: both mean no conversion can ever start.
        assert!(build(
            "      - { name: m, start_register: CMD, start_mask: 0x10, ready_register: CMD, ready_mask: 0x20, conversion_us: 100 }\n",
            GOOD_REGS
        )
        .is_err());
        assert!(build(
            "      - { name: m, start_register: OUT, start_mask: 0x01, ready_register: CMD, ready_mask: 0x10, conversion_us: 100 }\n",
            GOOD_REGS
        )
        .is_err());
        // A start_value with bits outside start_mask could never match.
        assert!(build(
            "      - { name: m, start_register: CMD, start_mask: 0x01, start_value: 0x02, ready_register: CMD, ready_mask: 0x10, conversion_us: 100 }\n",
            GOOD_REGS
        )
        .is_err());
        // A ready bit firmware COULD write would let a sketch forge readiness.
        assert!(build(
            "      - { name: m, start_register: CMD, start_mask: 0x01, ready_register: CMD, ready_mask: 0x02, conversion_us: 100 }\n",
            GOOD_REGS
        )
        .is_err());
        // data_ready needs a register-pointer device to gate a bit in.
        let cmd_mode = "type: dr_cmd\nbehavior:\n  primitive: i2c_device\n  i2c:\n    default_address: 0x10\n    commands:\n      - { name: c, code: 0x01 }\n    data_ready:\n      - { name: m, start_register: CMD, start_mask: 0x01, ready_register: CMD, ready_mask: 0x10, conversion_us: 100 }\n";
        assert!(GenericI2cDevice::from_yaml(cmd_mode, 0).is_err());
    }

    // ── data_ready is not VCNL4010-shaped ──────────────────────────────────

    /// The VCNL4010 puts the start bit and the ready bit in the SAME register.
    /// If the primitive only worked for that it would be a device feature with
    /// a schema, not a primitive. This fixture is the OTHER common shape, taken
    /// from the ST VL53L0X: the start bit lives in `SYSRANGE_START` (0x00), the
    /// ready bit in a different register `RESULT_INTERRUPT_STATUS` (0x13), and
    /// it is cleared by reading a third, `RESULT_RANGE_VAL` (0x1E). Adopting
    /// the primitive for it is YAML only — no Rust, no schema change.
    ///
    /// (The real VL53L0X has SINCE been migrated: `configs/devices/vl53l0x.yaml`
    /// is the shipping model and the hand-written `components/vl53l0x.rs` is
    /// deleted. It needed two more engine capabilities this fixture does not
    /// exercise — `auto_increment` for the 12-byte block read at 0x14, and
    /// `clear_on_write` for `SYSTEM_INTERRUPT_CLEAR`, since reading the range
    /// does NOT acknowledge on that part. See `tests/vl53l0x_migration_parity.rs`.
    /// This fixture stays as the minimal split-register shape.)
    const TOF_FIXTURE: &str = r#"
type: test_tof_data_ready_fixture
behavior:
  primitive: i2c_device
  i2c:
    default_address: 0x29
    registers:
      - { name: SYSRANGE_START, addr: 0x00, width: 1, endian: be, access: rw, reset: 0x00 }
      - { name: RESULT_INTERRUPT_STATUS, addr: 0x13, width: 1, endian: be, access: r, reset: 0x00 }
      - { name: RESULT_RANGE_VAL, addr: 0x1E, width: 2, endian: be, access: r, source: distance }
      - { name: MODEL_ID, addr: 0xC0, width: 1, endian: be, access: r, reset: 0xEE }
    data_ready:
      - name: range
        start_register: SYSRANGE_START
        start_mask: 0x01
        ready_register: RESULT_INTERRUPT_STATUS
        ready_mask: 0x07
        conversion_us: 33000
        clear_on_read: [RESULT_RANGE_VAL]
metadata:
  inputs:
    - { key: distance, label: "Distance", unit: mm, min: 0, max: 2000, default: 200 }
"#;

    /// Back-to-back ranging (0x02) measures again after each acknowledge; a
    /// single shot (0x01) and a stopped sensor do not.
    #[test]
    fn vl53l0x_ranges_back_to_back_until_stopped() {
        let yaml = include_str!("../../../../../configs/devices/vl53l0x.yaml");
        let samples = |mode: u8| {
            let mut d = GenericI2cDevice::from_yaml(yaml, 0).unwrap();
            d.advance_time_us(1);
            write8(&mut d, 0x00, mode);
            (0..3)
                .map(|_| {
                    d.advance_time_us(33_000);
                    let ready = read8(&mut d, 0x13) & 0x07;
                    write8(&mut d, 0x0B, 0x01);
                    assert_eq!(read8(&mut d, 0x13) & 0x07, 0, "the acknowledge clears it");
                    ready
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(samples(0x02), [4, 4, 4]);
        assert_eq!(samples(0x01), [4, 0, 0]);
        // Timed mode (0x04) waits the programmed 100 ms, not one conversion.
        let mut d = GenericI2cDevice::from_yaml(yaml, 0).unwrap();
        d.advance_time_us(1);
        write8(&mut d, 0x07, 100);
        write8(&mut d, 0x00, 0x04);
        let ready = [33_000, 67_000].map(|us| {
            d.advance_time_us(us);
            read8(&mut d, 0x13) & 0x07
        });
        assert_eq!(ready, [0, 4]);
    }

    /// `start_value` starts on a field VALUE, including all-zero: here MD[1]
    /// clear means measuring (the LSM303AGR magnetometer's CFG_REG_A_M shape).
    const MODE_FIELD_FIXTURE: &str = r#"
type: test_mode_field_data_ready_fixture
behavior:
  primitive: i2c_device
  i2c:
    default_address: 0x1E
    registers:
      - { name: CFG, addr: 0x60, width: 1, endian: le, access: rw, reset: 0x03 }
      - { name: STATUS, addr: 0x67, width: 1, endian: le, access: r, reset: 0x00 }
      - { name: OUT, addr: 0x68, width: 2, endian: le, access: r, source: x }
    data_ready:
      - name: xyz
        start_register: CFG
        start_mask: 0x02
        start_value: 0x00
        ready_register: STATUS
        ready_mask: 0x08
        conversion_us: 10000
        clear_on_read: [OUT]
metadata:
  inputs:
    - { key: x, label: "X", unit: uT, min: -100, max: 100, default: 0 }
"#;

    #[test]
    fn start_value_starts_on_an_all_zero_mode_field() {
        let mut d = GenericI2cDevice::from_yaml(MODE_FIELD_FIXTURE, 0).unwrap();
        d.advance_time_us(1);
        d.advance_time_us(20_000);
        assert_eq!(read8(&mut d, 0x67), 0x00, "reset MD = 11 is idle");
        write8(&mut d, 0x60, 0x8C); // MD = 00: continuous
        d.advance_time_us(9_999);
        assert_eq!(read8(&mut d, 0x67), 0x00, "one µs short of the period");
        d.advance_time_us(1);
        assert_eq!(read8(&mut d, 0x67), 0x08, "sample ready");
        read8(&mut d, 0x68); // result read clears and, still MD = 00, restarts
        assert_eq!(read8(&mut d, 0x67), 0x00, "cleared by the result read");
        d.advance_time_us(10_000);
        assert_eq!(read8(&mut d, 0x67), 0x08, "the next period completed");
        write8(&mut d, 0x60, 0x8F); // MD = 11: idle
        read8(&mut d, 0x68);
        d.advance_time_us(20_000);
        assert_eq!(read8(&mut d, 0x67), 0x00, "idle stops new samples");
    }

    fn accel_drdy() -> GenericI2cDevice {
        let mut d = GenericI2cDevice::from_yaml(
            include_str!("../../../../../configs/devices/lsm303agr_accel.yaml"),
            0,
        )
        .unwrap();
        d.advance_time_us(1);
        d
    }
    fn accel_drives(d: &mut GenericI2cDevice) -> Vec<bool> {
        d.take_pin_drives()
            .into_iter()
            .map(|(pin, level)| {
                assert_eq!(pin, "INT1");
                level
            })
            .collect()
    }
    #[test]
    fn lsm303agr_accel_drdy_all_enabled_high_bytes_in_any_order() {
        for enabled in 1..=7 {
            let mut d = accel_drdy();
            write8(&mut d, 0x22, 0x10);
            write8(&mut d, 0x20, 0x50 | enabled);
            accel_drives(&mut d);
            // An early high-byte read does not delay or acknowledge conversion.
            read8(&mut d, 0x29);
            d.advance_time_us(9_999);
            assert!(accel_drives(&mut d).is_empty());
            d.advance_time_us(1);
            assert_eq!(accel_drives(&mut d), vec![true]);
            let mut pending = enabled;
            assert_eq!(read8(&mut d, 0x27), 8 | pending);
            for low in [0x28, 0x2a, 0x2c] {
                read8(&mut d, low);
            }
            assert!(
                accel_drives(&mut d).is_empty(),
                "LSBs are not acknowledgement"
            );
            for (high, axis) in [(0x2d, 4), (0x29, 1), (0x2b, 2)] {
                let before = pending;
                read8(&mut d, high);
                pending &= !axis;
                if pending == 0 && before != 0 {
                    assert_eq!(accel_drives(&mut d), vec![false]);
                } else {
                    assert!(accel_drives(&mut d).is_empty());
                }
                assert_eq!(
                    read8(&mut d, 0x27),
                    if pending == 0 { 0 } else { 8 | pending }
                );
                // Repeated high-byte reads cannot acknowledge another axis or
                // postpone the next conversion after the final acknowledgement.
                read8(&mut d, high);
                assert!(accel_drives(&mut d).is_empty());
            }
            d.advance_time_us(10_000);
            assert_eq!(accel_drives(&mut d), vec![true]);
        }
    }
    #[test]
    fn lsm303agr_accel_drdy_route_polarity_and_enable_after_ready() {
        let mut d = accel_drdy();
        write8(&mut d, 0x20, 0x57);
        accel_drives(&mut d);
        d.advance_time_us(10_000);
        assert!(accel_drives(&mut d).is_empty());
        write8(&mut d, 0x22, 0x10);
        assert_eq!(accel_drives(&mut d), vec![true]);
        read8(&mut d, 0x29);
        assert!(accel_drives(&mut d).is_empty());
        write8(&mut d, 0x22, 0);
        assert_eq!(accel_drives(&mut d), vec![false]);
        write8(&mut d, 0x22, 0x10);
        assert_eq!(accel_drives(&mut d), vec![true]);
        write8(&mut d, 0x25, 2); // H_LACTIVE: active-low
        assert_eq!(accel_drives(&mut d), vec![false]);
        read8(&mut d, 0x2b);
        assert!(accel_drives(&mut d).is_empty());
        read8(&mut d, 0x2d);
        assert_eq!(
            accel_drives(&mut d),
            vec![true],
            "inactive is high in active-low mode"
        );
        d.advance_time_us(10_000);
        assert_eq!(accel_drives(&mut d), vec![false]);
        write8(&mut d, 0x25, 0);
        assert_eq!(accel_drives(&mut d), vec![true]);
    }
    #[test]
    fn lsm303agr_accel_drdy_rearm_cancellation_and_no_enabled_axes() {
        let mut d = accel_drdy();
        write8(&mut d, 0x22, 0x10);
        write8(&mut d, 0x20, 0x57);
        accel_drives(&mut d);
        d.advance_time_us(10_000);
        assert_eq!(accel_drives(&mut d), vec![true]);
        read8(&mut d, 0x29);
        write8(&mut d, 0x20, 0x57); // new conversion forgets prior acknowledgement
        assert_eq!(accel_drives(&mut d), vec![false]);
        d.advance_time_us(10_000);
        assert_eq!(accel_drives(&mut d), vec![true]);
        read8(&mut d, 0x2b);
        read8(&mut d, 0x2d);
        assert!(accel_drives(&mut d).is_empty(), "X must be read again");
        read8(&mut d, 0x29);
        assert_eq!(accel_drives(&mut d), vec![false]);
        write8(&mut d, 0x20, 0x07); // power-down cancels pending
        d.advance_time_us(20_000);
        assert!(accel_drives(&mut d).is_empty());
        write8(&mut d, 0x20, 0x50); // no axes enabled
        d.advance_time_us(20_000);
        assert!(accel_drives(&mut d).is_empty());
        assert_eq!(read8(&mut d, 0x27), 0);
        let mut fresh = accel_drdy();
        assert_eq!(read8(&mut fresh, 0x20), 7);
        assert_eq!(read8(&mut fresh, 0x22), 0);
        assert_eq!(read8(&mut fresh, 0x25), 0);
        assert!(accel_drives(&mut fresh).is_empty());
    }
    #[test]
    fn lsm303agr_accel_drdy_invalid_all_result_groups_are_rejected() {
        let source = include_str!("../../../../../configs/devices/lsm303agr_accel.yaml");
        for invalid in [
            source.replace("register: OUT_X_A", "register: MISSING"),
            source.replace("register: OUT_Y_A", "register: OUT_X_A"),
            source.replace("enable_mask: 0x01", "enable_mask: 0x100"),
            source.replace("ready_mask: 0x01", "ready_mask: 0x08"),
            source.replace("ready_mask: 0x01", "ready_mask: 0x100"),
            source.replace(
                "        clear_on_read_all:",
                "        clear_on_read: [OUT_X_A]\n        clear_on_read_all:",
            ),
        ] {
            assert!(GenericI2cDevice::from_yaml(&invalid, 0).is_err());
        }
    }

    #[test]
    fn lsm303agr_accel_drdy_idle_axis_change_preserves_completed_group_consistency() {
        // Explicit internal model contract, not a silicon reconfiguration
        // qualification: completed results keep their original enabled set.
        let mut d = accel_drdy();
        write8(&mut d, 0x22, 0x10);
        write8(&mut d, 0x20, 0x57);
        accel_drives(&mut d);
        d.advance_time_us(10_000);
        assert_eq!(accel_drives(&mut d), vec![true]);
        read8(&mut d, 0x29);
        assert_eq!(read8(&mut d, 0x27), 0x0e);
        write8(&mut d, 0x20, 0x01); // idle; X retained, Y/Z now disabled
        assert!(
            accel_drives(&mut d).is_empty(),
            "completed group is retained"
        );
        assert_eq!(read8(&mut d, 0x27), 0x0e, "status and IRQ agree");
        read8(&mut d, 0x28); // a later X low read cannot restore acknowledged X
        read8(&mut d, 0x29);
        assert_eq!(read8(&mut d, 0x27), 0x0e);
        read8(&mut d, 0x2b);
        assert_eq!(read8(&mut d, 0x27), 0x0c);
        assert!(accel_drives(&mut d).is_empty());
        read8(&mut d, 0x2d);
        assert_eq!(accel_drives(&mut d), vec![false]);
        assert_eq!(read8(&mut d, 0x27), 0);
        d.advance_time_us(20_000);
        assert!(accel_drives(&mut d).is_empty());
        write8(&mut d, 0x20, 0x53); // next conversion captures X/Y only
        d.advance_time_us(10_000);
        assert_eq!(accel_drives(&mut d), vec![true]);
        assert_eq!(read8(&mut d, 0x27), 0x0b);
        read8(&mut d, 0x29);
        read8(&mut d, 0x2b);
        assert_eq!(accel_drives(&mut d), vec![false]);
    }

    #[test]
    fn lsm303agr_accel_drdy_new_conversion_with_no_axes_drops_old_completed_group() {
        let mut d = accel_drdy();
        write8(&mut d, 0x22, 0x10);
        write8(&mut d, 0x20, 0x57);
        accel_drives(&mut d);
        d.advance_time_us(10_000);
        assert_eq!(accel_drives(&mut d), vec![true]);
        write8(&mut d, 0x20, 0x50); // active ODR but all axes disabled
        assert_eq!(accel_drives(&mut d), vec![false]);
        assert_eq!(read8(&mut d, 0x27), 0, "empty new group is not stale data");
        d.advance_time_us(20_000);
        assert!(accel_drives(&mut d).is_empty());
        write8(&mut d, 0x20, 0x51);
        d.advance_time_us(10_000);
        assert_eq!(accel_drives(&mut d), vec![true]);
        assert_eq!(read8(&mut d, 0x27), 9);
        read8(&mut d, 0x29);
        assert_eq!(accel_drives(&mut d), vec![false]);
    }

    #[test]
    fn lsm303agr_accel_drdy_active_low_mask_and_reenable_mid_group() {
        let mut d = accel_drdy();
        write8(&mut d, 0x25, 2);
        assert_eq!(accel_drives(&mut d), vec![true], "inactive raw high");
        write8(&mut d, 0x20, 0x53);
        d.advance_time_us(10_000);
        assert!(accel_drives(&mut d).is_empty(), "route still masked");
        write8(&mut d, 0x22, 0x10);
        assert_eq!(accel_drives(&mut d), vec![false]);
        read8(&mut d, 0x29); // high first; no preceding low byte needed
        assert_eq!(read8(&mut d, 0x27), 0x0a);
        write8(&mut d, 0x22, 0);
        assert_eq!(
            accel_drives(&mut d),
            vec![true],
            "mask gives inactive level"
        );
        write8(&mut d, 0x22, 0x10);
        assert_eq!(accel_drives(&mut d), vec![false], "Y still pending");
        read8(&mut d, 0x2b);
        assert_eq!(accel_drives(&mut d), vec![true]);
        read8(&mut d, 0x2a); // low byte after high cannot restore readiness
        assert_eq!(read8(&mut d, 0x27), 0);
    }

    #[test]
    fn lsm303agr_accel_drdy_controls_detect_actual_descriptor_mutations() {
        fn control(source: &str) {
            let mut d = GenericI2cDevice::from_yaml(source, 0).unwrap();
            d.advance_time_us(1);
            write8(&mut d, 0x20, 0x57);
            accel_drives(&mut d);
            d.advance_time_us(10_000);
            assert!(accel_drives(&mut d).is_empty(), "route off");
            write8(&mut d, 0x22, 0x10);
            assert_eq!(accel_drives(&mut d), vec![true], "enable after ready");
            read8(&mut d, 0x29);
            assert!(accel_drives(&mut d).is_empty(), "X alone cannot clear IRQ");
            assert_eq!(read8(&mut d, 0x27), 0x0e, "Y/Z still ready");
            write8(&mut d, 0x25, 2);
            assert_eq!(accel_drives(&mut d), vec![false], "active-low assertion");
            read8(&mut d, 0x2b);
            assert!(accel_drives(&mut d).is_empty());
            read8(&mut d, 0x2d);
            assert_eq!(accel_drives(&mut d), vec![true], "active-low release");
        }
        let source = include_str!("../../../../../configs/devices/lsm303agr_accel.yaml");
        control(source);
        let group = "        clear_on_read_all:\n          - { register: OUT_X_A, enable_mask: 0x01, ready_mask: 0x01 }\n          - { register: OUT_Y_A, enable_mask: 0x02, ready_mask: 0x02 }\n          - { register: OUT_Z_A, enable_mask: 0x04, ready_mask: 0x04 }";
        let mutants = [
            source
                .replace(group, "        clear_on_read: [OUT_X_A, OUT_Y_A, OUT_Z_A]")
                .replace("ready_mask: 0x08", "ready_mask: 0x0f"),
            source.replace("value: \"var(pending) & 6\"", "value: 0"),
            source.replace("((reg(CTRL_REG3_A) & 0x10) != 0)", "1"),
            source.replace("((reg(CTRL_REG6_A) & 2) != 0)", "0"),
        ];
        for (index, mutant) in mutants.iter().enumerate() {
            assert_ne!(
                source, mutant,
                "mutation {index} must change actual descriptor"
            );
            assert!(
                std::panic::catch_unwind(|| control(mutant)).is_err(),
                "mutation {index} must be detected"
            );
        }
    }

    // AN4825 Rev1 section 3.3.3: the magnetometer's native DRDY is
    // active high and clears on any output HIGH byte, unlike acceleration.
    fn mag_drdy() -> GenericI2cDevice {
        let mut d = GenericI2cDevice::from_yaml(
            include_str!("../../../../../configs/devices/lsm303agr_mag.yaml"),
            0,
        )
        .unwrap();
        d.advance_time_us(1);
        d
    }

    fn mag_drives(d: &mut GenericI2cDevice) -> Vec<bool> {
        d.take_pin_drives()
            .into_iter()
            .map(|(pin, level)| {
                assert_eq!(pin, "DRDY");
                level
            })
            .collect()
    }

    #[test]
    fn lsm303agr_mag_drdy_autonomous_deadline_route_and_read_clear() {
        let mut d = mag_drdy();
        assert_eq!(read8(&mut d, 0x62), 0);
        assert_eq!(read8(&mut d, 0x60), 3);
        d.advance_time_us(20_000);
        assert!(
            mag_drives(&mut d).is_empty(),
            "reset idle has no completion"
        );
        write8(&mut d, 0x62, 1);
        write8(&mut d, 0x60, 0x8c); // continuous 100 Hz
        assert_eq!(mag_drives(&mut d), vec![false]);
        d.advance_time_us(9_999);
        assert!(mag_drives(&mut d).is_empty());
        d.advance_time_us(1);
        assert_eq!(
            mag_drives(&mut d),
            vec![true],
            "no status poll made the edge"
        );
        for register in [0x67, 0x64, 0x4f, 0x68, 0x6a, 0x6c] {
            read8(&mut d, register);
            assert!(
                mag_drives(&mut d).is_empty(),
                "{register:#x} must not acknowledge"
            );
        }
        assert_eq!(read8(&mut d, 0x67) & 8, 8);
        read8(&mut d, 0x69); // high-byte-only read is sufficient
        assert_eq!(mag_drives(&mut d), vec![false]);
        assert_eq!(read8(&mut d, 0x67) & 8, 0);
        d.advance_time_us(10_000);
        assert_eq!(mag_drives(&mut d), vec![true]);
    }

    #[test]
    fn lsm303agr_mag_drdy_enable_after_ready_and_mask_preserve_sample() {
        let mut d = mag_drdy();
        write8(&mut d, 0x60, 0x8c);
        assert_eq!(mag_drives(&mut d), vec![false]);
        d.advance_time_us(10_000);
        assert!(mag_drives(&mut d).is_empty(), "route reset disabled");
        write8(&mut d, 0x62, 1);
        assert_eq!(
            mag_drives(&mut d),
            vec![true],
            "enable exposes completed sample"
        );
        write8(&mut d, 0x62, 0);
        assert_eq!(mag_drives(&mut d), vec![false]);
        assert_eq!(read8(&mut d, 0x67) & 8, 8, "mask is not acknowledgement");
        write8(&mut d, 0x62, 1);
        assert_eq!(mag_drives(&mut d), vec![true]);
        // IEA controls threshold INT, not DRDY polarity (AN4825 3.6.1).
        write8(&mut d, 0x63, 0xe4);
        assert!(mag_drives(&mut d).is_empty());
        read8(&mut d, 0x6b);
        assert_eq!(mag_drives(&mut d), vec![false]);
    }

    #[test]
    fn lsm303agr_mag_drdy_all_output_high_bytes_acknowledge() {
        for high in [0x69, 0x6b, 0x6d] {
            let mut d = mag_drdy();
            write8(&mut d, 0x62, 1);
            write8(&mut d, 0x60, 0x8c);
            mag_drives(&mut d);
            d.advance_time_us(10_000);
            assert_eq!(mag_drives(&mut d), vec![true]);
            read8(&mut d, high);
            assert_eq!(mag_drives(&mut d), vec![false], "high {high:#x}");
            assert_eq!(read8(&mut d, 0x67) & 8, 0);
        }
    }

    #[test]
    fn lsm303agr_mag_drdy_idle_cancels_pending_and_retains_ready_until_read() {
        let mut d = mag_drdy();
        write8(&mut d, 0x62, 1);
        write8(&mut d, 0x60, 0x8c);
        mag_drives(&mut d);
        d.advance_time_us(9_999);
        write8(&mut d, 0x60, 0x8f);
        d.advance_time_us(20_000);
        assert!(
            mag_drives(&mut d).is_empty(),
            "no stale completion after idle"
        );
        write8(&mut d, 0x60, 0x8c);
        mag_drives(&mut d);
        d.advance_time_us(10_000);
        assert_eq!(mag_drives(&mut d), vec![true]);
        write8(&mut d, 0x60, 0x8f);
        assert!(mag_drives(&mut d).is_empty());
        read8(&mut d, 0x6d);
        assert_eq!(mag_drives(&mut d), vec![false]);
        d.advance_time_us(20_000);
        assert!(mag_drives(&mut d).is_empty());
        assert_eq!(read8(&mut d, 0x67) & 8, 0);
        let mut fresh = mag_drdy();
        assert!(
            mag_drives(&mut fresh).is_empty(),
            "new external device resets idle"
        );
        assert_eq!(read8(&mut fresh, 0x62), 0);
    }

    fn autonomous_fixture() -> String {
        TOF_FIXTURE.replace(
            "metadata:\n",
            r#"  outputs: [INT]
  rules:
    - on: { data_ready: range }
      do: [ { pin: INT, level: 0 } ]
    - on: { read: RESULT_RANGE_VAL }
      do: [ { pin: INT, level: 1 } ]
metadata:
"#,
        )
    }

    #[test]
    fn data_ready_start_register_rejects_invalid_widths_without_panicking() {
        for (subscribed, fixture) in [
            (false, TOF_FIXTURE.to_owned()),
            (true, autonomous_fixture()),
        ] {
            for width in [0, 5, 255] {
                let yaml = fixture.replace(
                    "SYSRANGE_START, addr: 0x00, width: 1",
                    &format!("SYSRANGE_START, addr: 0x00, width: {width}"),
                );
                assert_ne!(yaml, fixture);
                let result = std::panic::catch_unwind(|| GenericI2cDevice::from_yaml(&yaml, 0))
                    .unwrap_or_else(|_| {
                        panic!("width {width}, subscribed {subscribed}: descriptor load panicked")
                    });
                let error = err_of(result, "invalid data-ready start-register width");
                assert!(
                    error.contains("start_register 'SYSRANGE_START'")
                        && error.contains(&format!("unsupported width {width}; expected 1..=4")),
                    "width {width}, subscribed {subscribed}: {error}"
                );
            }
        }
    }

    #[test]
    fn data_ready_start_register_accepts_each_u32_width_and_byte_order() {
        for width in 1u8..=4 {
            for endian in ["be", "le"] {
                for auto_increment in [false, true] {
                    let yaml = autonomous_fixture()
                        .replace(
                            "SYSRANGE_START, addr: 0x00, width: 1, endian: be",
                            &format!(
                                "SYSRANGE_START, addr: 0x00, width: {width}, endian: {endian}"
                            ),
                        )
                        .replace(
                            "default_address: 0x29",
                            &format!("default_address: 0x29\n    auto_increment: {auto_increment}"),
                        );
                    let mut d = GenericI2cDevice::from_yaml(&yaml, 0).unwrap();
                    let bytes = if endian == "be" {
                        1u32.to_be_bytes()[4 - usize::from(width)..].to_vec()
                    } else {
                        1u32.to_le_bytes()[..usize::from(width)].to_vec()
                    };
                    d.advance_time_us(1);
                    d.start();
                    d.write(0);
                    for byte in bytes {
                        d.write(byte);
                    }
                    d.stop();
                    assert_eq!(
                        d.dr_state[0],
                        DataReadyState::Converting(33_001),
                        "width {width}, endian {endian}, auto_increment {auto_increment}"
                    );
                    d.advance_time_us(32_999);
                    assert!(d.take_pin_drives().is_empty());
                    d.advance_time_us(1);
                    assert_eq!(
                        d.take_pin_drives(),
                        vec![("INT".to_owned(), false)],
                        "width {width}, endian {endian}, auto_increment {auto_increment}"
                    );
                }
            }
        }
    }

    #[test]
    fn zero_duration_is_rejected_only_for_subscribed_conversions() {
        let subscribed = autonomous_fixture().replace("conversion_us: 33000", "conversion_us: 0");
        assert_ne!(subscribed, autonomous_fixture());
        let error = match GenericI2cDevice::from_yaml(&subscribed, 0) {
            Ok(_) => panic!("zero-duration subscribed conversion was accepted"),
            Err(error) => format!("{error:#}"),
        };
        assert!(error.contains("zero-duration conversion"), "{error}");

        let legacy = TOF_FIXTURE.replace("conversion_us: 33000", "conversion_us: 0");
        assert_ne!(legacy, TOF_FIXTURE);
        let mut d = GenericI2cDevice::from_yaml(&legacy, 0).unwrap();
        d.advance_time_us(1);
        write8(&mut d, 0x00, 1);
        assert_eq!(read8(&mut d, 0x13), 7, "legacy read-driven readiness");
        assert_eq!(d.dr_state[0], DataReadyState::Ready);
    }

    #[test]
    fn subscribed_start_register_rejects_implicit_writers_only_on_that_register() {
        fn with_writer(yaml: &str, kind: &str, target: &str) -> String {
            match kind {
                "read_clear" => yaml.replace(
                    &format!("name: {target}, addr:"),
                    &format!("name: {target}, on_read: clear, addr:"),
                ),
                "update_name" | "update_pointer" => {
                    let trigger = if kind == "update_name" {
                        format!("register: {target}")
                    } else if target == "SYSRANGE_START" {
                        "pointer: 0x00".into()
                    } else {
                        "pointer: 0xC0".into()
                    };
                    yaml.replace(
                        "    data_ready:\n",
                        &format!("    updates:\n      - trigger: {{ read_complete: {{ {trigger} }} }}\n        action: {{ add_wrap: {{ add: -1, max: 1, reset: 0 }} }}\n    data_ready:\n"),
                    )
                }
                "indexed" => yaml
                    .replace(
                        "    default_address: 0x29\n",
                        "    default_address: 0x29\n    auto_increment: true\n",
                    )
                    .replace(
                        "    data_ready:\n",
                        &format!("      - {{ name: NVM_STROBE, addr: 0x30, width: 1, endian: be, access: rw, write_mask: 0x7f, reset: 0 }}\n    indexed_tables:\n      - {{ name: nvm, index_register: MODEL_ID, strobe_register: NVM_STROBE, strobe_mask: 0x80, data_register: {target} }}\n    data_ready:\n"),
                    ),
                _ => unreachable!(),
            }
        }
        for kind in ["read_clear", "update_name", "update_pointer", "indexed"] {
            let original = autonomous_fixture();
            let subscribed = with_writer(&original, kind, "SYSRANGE_START");
            assert_ne!(subscribed, original, "fixture mutation for {kind}");
            let error = match GenericI2cDevice::from_yaml(&subscribed, 0) {
                Ok(_) => panic!("subscribed start register accepted {kind}"),
                Err(error) => format!("{error:#}"),
            };
            assert!(
                error.contains("subscribed data-ready start register"),
                "{error}"
            );
            let legacy = with_writer(TOF_FIXTURE, kind, "SYSRANGE_START");
            GenericI2cDevice::from_yaml(&legacy, 0)
                .expect("unsubscribed legacy writer stays valid");
            let unrelated = with_writer(&original, kind, "MODEL_ID");
            GenericI2cDevice::from_yaml(&unrelated, 0).expect("unrelated writer stays valid");
        }
    }

    #[test]
    fn self_clearing_start_is_a_completed_command_not_cancellation() {
        let yaml = autonomous_fixture()
            .replace(
                "    default_address: 0x29\n",
                "    default_address: 0x29\n    auto_increment: true\n",
            )
            .replace(
                "name: SYSRANGE_START, addr: 0x00, width: 1, endian: be, access: rw, reset: 0x00 }",
                "name: SYSRANGE_START, addr: 0x00, width: 1, endian: be, access: rw, reset: 0x00, self_clearing: 1 }",
            );
        let mut d = GenericI2cDevice::from_yaml(&yaml, 0).unwrap();
        d.advance_time_us(1);
        write8(&mut d, 0x00, 1);
        assert_eq!(read8(&mut d, 0x00), 0, "the GO bit cleared after starting");
        d.advance_time_us(33_000);
        assert_eq!(d.take_pin_drives(), vec![("INT".to_string(), false)]);
    }

    #[test]
    fn subscribed_start_register_rejects_fifo_reflection_without_changing_legacy() {
        fn add_fifo(yaml: &str, field: &str, watermark: bool) -> String {
            let yaml = yaml
                .replace(
                    "name: SYSRANGE_START, addr: 0x00, width: 1, endian: be, access: rw, reset: 0x00 }",
                    "name: SYSRANGE_START, addr: 0x00, width: 1, endian: be, access: rw, reset: 0x00, bits: [{ name: GO, shift: 0 }] }",
                )
                .replace(
                    "name: MODEL_ID, addr: 0xC0, width: 1, endian: be, access: r, reset: 0xEE }",
                    "name: MODEL_ID, addr: 0xC0, width: 1, endian: be, access: r, reset: 0xEE, bits: [{ name: GO, shift: 0 }] }",
                );
            let reflection = if watermark {
                format!("watermark: {{ entries: 1, set: {field} }}")
            } else {
                format!("count: {field}")
            };
            yaml.replace(
                "metadata:\n",
                &format!(
                    "  fifos:\n    - {{ name: samples, depth: 4, {reflection} }}\nmetadata:\n"
                ),
            )
        }
        for watermark in [false, true] {
            let subscribed = add_fifo(&autonomous_fixture(), "SYSRANGE_START.GO", watermark);
            let error = match GenericI2cDevice::from_yaml(&subscribed, 0) {
                Ok(_) => panic!("subscribed start register accepted FIFO reflection"),
                Err(error) => format!("{error:#}"),
            };
            assert!(
                error.contains("cannot reflect into start register"),
                "{error}"
            );
            let legacy = add_fifo(TOF_FIXTURE, "SYSRANGE_START.GO", watermark);
            GenericI2cDevice::from_yaml(&legacy, 0).expect("unsubscribed legacy FIFO stays valid");
            let unrelated = add_fifo(&autonomous_fixture(), "MODEL_ID.GO", watermark);
            GenericI2cDevice::from_yaml(&unrelated, 0)
                .expect("reflection into an unrelated register stays valid");
        }
    }

    #[test]
    fn subscribed_start_register_rule_writes_are_rejected_without_changing_legacy() {
        for action in [
            "{ write: { register: SYSRANGE_START, value: 0 } }",
            "{ set: { register: SYSRANGE_START, mask: 1 } }",
            "{ clear: { register: SYSRANGE_START, mask: 1 } }",
        ] {
            // An unrelated event may modify the start register just as an
            // event from a different conversion could; inspect every rule.
            let extra_rule = format!("  rules:\n    - on: start\n      do: [ {action} ]\n");
            let subscribed = autonomous_fixture().replace(
                "  rules:\n",
                &format!("  rules:\n    - on: start\n      do: [ {action} ]\n"),
            );
            let err = match GenericI2cDevice::from_yaml(&subscribed, 0) {
                Ok(_) => panic!("subscribed conversion accepted {action}"),
                Err(err) => format!("{err:#}"),
            };
            assert!(err.contains("cannot modify start register"), "{err}");

            let legacy = TOF_FIXTURE.replace("metadata:\n", &format!("{extra_rule}metadata:\n"));
            GenericI2cDevice::from_yaml(&legacy, 0).expect("unsubscribed legacy rule stays valid");
        }
        let unrelated = autonomous_fixture().replace(
            "  rules:\n",
            "  rules:\n    - on: start\n      do: [ { write: { register: MODEL_ID, value: 0 } } ]\n",
        );
        GenericI2cDevice::from_yaml(&unrelated, 0).expect("unrelated register remains valid");
    }

    #[test]
    fn subscribed_data_ready_fires_once_on_clock_without_a_register_read() {
        let mut d = GenericI2cDevice::from_yaml(&autonomous_fixture(), 0).unwrap();
        d.advance_time_us(1);
        write8(&mut d, 0x00, 1);
        d.advance_time_us(32_999);
        assert_eq!(d.dr_state[0], DataReadyState::Converting(33_001));
        assert!(d.take_pin_drives().is_empty());
        d.advance_time_us(1);
        assert_eq!(d.dr_state[0], DataReadyState::Ready);
        assert_eq!(d.take_pin_drives(), vec![("INT".to_string(), false)]);
        d.advance_time_us(10);
        assert!(
            d.take_pin_drives().is_empty(),
            "ready is an edge, not a repeated event"
        );
        assert_eq!(read8(&mut d, 0x13), 7);
        read8(&mut d, 0x1e);
        assert_eq!(d.take_pin_drives(), vec![("INT".to_string(), true)]);
        d.advance_time_us(33_000);
        assert_eq!(d.take_pin_drives(), vec![("INT".to_string(), false)]);
    }

    #[test]
    fn autonomous_events_follow_deadline_order_when_one_advance_spans_both() {
        let yaml = r#"
type: ordered_ready_probe
behavior:
  primitive: i2c_device
  i2c:
    default_address: 0x20
    registers:
      - { name: START, addr: 0, width: 1, endian: be, access: rw, reset: 0 }
      - { name: STATUS, addr: 1, width: 1, endian: be, access: r, reset: 0 }
    data_ready:
      - { name: later, start_register: START, start_mask: 1, ready_register: STATUS, ready_mask: 1, conversion_us: 20 }
      - { name: earlier, start_register: START, start_mask: 2, ready_register: STATUS, ready_mask: 2, conversion_us: 10 }
  outputs: [FIRST, SECOND]
  rules:
    - on: { data_ready: earlier }
      do: [ { pin: FIRST, level: 1 } ]
    - on: { data_ready: later }
      do: [ { pin: SECOND, level: 1 } ]
"#;
        let mut d = GenericI2cDevice::from_yaml(yaml, 0).unwrap();
        d.advance_time_us(1);
        write8(&mut d, 0, 3);
        d.advance_time_us(20);
        assert_eq!(
            d.take_pin_drives(),
            vec![("FIRST".into(), true), ("SECOND".into(), true)]
        );
    }

    #[test]
    fn stopping_a_subscribed_conversion_cancels_its_pending_event() {
        let mut d = GenericI2cDevice::from_yaml(&autonomous_fixture(), 0).unwrap();
        d.advance_time_us(1);
        write8(&mut d, 0x00, 1);
        d.advance_time_us(10_000);
        write8(&mut d, 0x00, 0);
        d.advance_time_us(100_000);
        assert_eq!(d.dr_state[0], DataReadyState::Idle);
        assert!(d.take_pin_drives().is_empty());
        write8(&mut d, 0x00, 1);
        d.advance_time_us(33_000);
        assert_eq!(d.take_pin_drives(), vec![("INT".to_string(), false)]);
    }

    #[test]
    fn unsubscribed_data_ready_preserves_read_driven_promotion() {
        let mut d = GenericI2cDevice::from_yaml(TOF_FIXTURE, 0).unwrap();
        d.advance_time_us(1);
        write8(&mut d, 0x00, 1);
        d.advance_time_us(33_000);
        assert_eq!(d.dr_state[0], DataReadyState::Converting(33_001));
        assert_eq!(read8(&mut d, 0x13), 7);
        assert_eq!(d.dr_state[0], DataReadyState::Ready);
    }

    #[test]
    fn data_ready_event_must_identify_one_declared_conversion() {
        let yaml = autonomous_fixture();
        assert!(GenericI2cDevice::from_yaml(
            &yaml.replace("data_ready: range", "data_ready: missing"),
            0
        )
        .is_err());
        let duplicate = yaml.replace("      - name: range\n", "      - name: range\n        start_register: SYSRANGE_START\n        start_mask: 0x01\n        ready_register: RESULT_INTERRUPT_STATUS\n        ready_mask: 0x07\n        conversion_us: 33000\n      - name: range\n");
        assert!(GenericI2cDevice::from_yaml(&duplicate, 0).is_err());
        let mixed_timer = yaml
            .replace(
                "  outputs: [INT]",
                "  timers: [{ name: clock, period_us: 100, on_fire: [] }]\n  outputs: [INT]",
            )
            .replace(
                "  rules:\n",
                "  rules:\n    - on: { timer: clock }\n      do: [ { pin: INT, level: 1 } ]\n",
            );
        let timer_without_subscription =
            mixed_timer.replace("on: { data_ready: range }", "on: { write: SYSRANGE_START }");
        assert_ne!(timer_without_subscription, mixed_timer);
        GenericI2cDevice::from_yaml(&timer_without_subscription, 0)
            .expect("timer with a listener and no data-ready subscription is valid");
        let err = match GenericI2cDevice::from_yaml(&mixed_timer, 0) {
            Ok(_) => panic!("timer and data-ready event combination was accepted"),
            Err(err) => format!("{err:#}"),
        };
        assert!(err.contains("cannot yet be combined"), "{err}");
    }

    #[test]
    fn a_second_device_shape_adopts_data_ready_in_yaml_only() {
        let mut d = GenericI2cDevice::from_yaml(TOF_FIXTURE, 0).unwrap();
        d.advance_time_us(1); // honest µs source present
        assert_eq!(read8(&mut d, 0xC0), 0xEE, "identification is untouched");
        assert_eq!(
            read8(&mut d, 0x13),
            0x00,
            "no ranging started ⇒ the interrupt status is clear"
        );
        write8(&mut d, 0x00, 0x01); // SYSRANGE_START
        assert_eq!(read8(&mut d, 0x13), 0x00, "measuring");
        d.advance_time_us(32_999);
        assert_eq!(read8(&mut d, 0x13), 0x00, "one µs short of the budget");
        d.advance_time_us(1);
        assert_eq!(read8(&mut d, 0x13), 0x07, "the range is ready");
        // The flag lives in a different register from the start bit, and is
        // cleared by reading a third.
        assert_eq!(read_reg(&mut d, 0x1E, 2), vec![0x00, 0xC8], "200 mm");
        assert_eq!(
            read8(&mut d, 0x13),
            0x00,
            "reading the range consumed the result"
        );
        // Still in continuous mode (the start bit is set), so it re-arms.
        d.advance_time_us(33_000);
        assert_eq!(read8(&mut d, 0x13), 0x07);
    }

    #[test]
    fn write_mask_protects_bits_outside_it() {
        // Independent of data_ready: an rw register with a write_mask keeps the
        // bits silicon owns, and an absent mask still replaces the whole word.
        let yaml = "type: wm\nbehavior:\n  primitive: i2c_device\n  i2c:\n    \
             default_address: 0x10\n    registers:\n      \
             - { name: A, addr: 0x00, width: 1, endian: be, access: rw, write_mask: 0x0F, reset: 0xA0 }\n      \
             - { name: B, addr: 0x01, width: 1, endian: be, access: rw, reset: 0xA0 }\n";
        let mut d = GenericI2cDevice::from_yaml(yaml, 0).unwrap();
        write8(&mut d, 0x00, 0xFF);
        assert_eq!(
            read8(&mut d, 0x00),
            0xAF,
            "high nibble kept, low nibble set"
        );
        write8(&mut d, 0x01, 0xFF);
        assert_eq!(read8(&mut d, 0x01), 0xFF, "no mask ⇒ full replacement");
    }

    // ─── Tier 1: register side effects (`on_read` / `on_write`) ────────────

    /// A fictional interrupt-status part: one write-1-to-clear register, one
    /// write-0-to-clear, one one-to-set, and a clear-on-read status — the four
    /// SystemRDL actions on one device, each spelled with a DIFFERENT alias so
    /// the alias table is exercised rather than assumed.
    const SIDE_EFFECT_FIXTURE: &str = r#"
type: test_i2c_side_effect_fixture
behavior:
  primitive: i2c_device
  i2c:
    default_address: 0x40
    registers:
      - { name: INT_STATUS, addr: 0x00, width: 1, endian: be, access: rw, reset: 0xF0, on_write: one_to_clear }
      - { name: INT_LATCH, addr: 0x01, width: 1, endian: be, access: rw, reset: 0xFF, on_write: write_zero_to_clear }
      - { name: INT_ENABLE, addr: 0x02, width: 1, endian: be, access: rw, reset: 0x00, on_write: oneToSet }
      - { name: FAULT, addr: 0x03, width: 1, endian: be, access: rw, reset: 0x3C, on_read: clear }
      - { name: MASKED_W1C, addr: 0x04, width: 1, endian: be, access: rw, reset: 0xFF, write_mask: 0x0F, on_write: w1c }
      - { name: WIDE_W1C, addr: 0x05, width: 2, endian: be, access: rw, reset: 0xFFFF, on_write: one_to_clear }
"#;

    /// The error text of a descriptor that must fail to load. `expect_err`
    /// would need `Debug` on the device, which it deliberately does not have.
    fn err_of(result: Result<GenericI2cDevice>, what: &str) -> String {
        match result {
            Ok(_) => panic!("{what} must be rejected, but it loaded"),
            Err(e) => e.to_string(),
        }
    }

    fn side_effects() -> GenericI2cDevice {
        GenericI2cDevice::from_yaml(SIDE_EFFECT_FIXTURE, 0).unwrap()
    }

    /// The same map with byte-wise pointer auto-increment, which reaches a
    /// different store path (`write_byte_at`) and a different read path.
    fn side_effects_ai() -> GenericI2cDevice {
        let yaml = SIDE_EFFECT_FIXTURE.replace(
            "    default_address: 0x40",
            "    default_address: 0x40\n    auto_increment: true",
        );
        GenericI2cDevice::from_yaml(&yaml, 0).unwrap()
    }

    #[test]
    fn one_to_clear_clears_the_bits_written_as_one() {
        for (label, mut d) in [("pointed", side_effects()), ("burst", side_effects_ai())] {
            assert_eq!(read8(&mut d, 0x00), 0xF0, "{label}: reset");
            write8(&mut d, 0x00, 0x30);
            assert_eq!(read8(&mut d, 0x00), 0xC0, "{label}: 0xF0 & !0x30");
            // A 0 is inert — the acknowledge idiom only ever clears.
            write8(&mut d, 0x00, 0x00);
            assert_eq!(
                read8(&mut d, 0x00),
                0xC0,
                "{label}: writing 0 changes nothing"
            );
        }
    }

    #[test]
    fn zero_to_clear_clears_the_bits_written_as_zero() {
        for (label, mut d) in [("pointed", side_effects()), ("burst", side_effects_ai())] {
            write8(&mut d, 0x01, 0x0F);
            assert_eq!(read8(&mut d, 0x01), 0x0F, "{label}: 0xFF & 0x0F");
        }
    }

    #[test]
    fn one_to_set_sets_the_bits_written_as_one() {
        for (label, mut d) in [("pointed", side_effects()), ("burst", side_effects_ai())] {
            write8(&mut d, 0x02, 0x01);
            write8(&mut d, 0x02, 0x80);
            assert_eq!(read8(&mut d, 0x02), 0x81, "{label}: writes accumulate");
        }
    }

    #[test]
    fn a_write_action_cannot_reach_bits_outside_the_write_mask() {
        // `write_mask` says which bits firmware owns; `on_write` says what
        // touching them does. A w1c write of 0xFF must clear only the low
        // nibble the mask exposes.
        for (label, mut d) in [("pointed", side_effects()), ("burst", side_effects_ai())] {
            write8(&mut d, 0x04, 0xFF);
            assert_eq!(
                read8(&mut d, 0x04),
                0xF0,
                "{label}: high nibble is silicon's"
            );
        }
    }

    #[test]
    fn a_burst_write_one_to_clear_touches_only_the_byte_it_carries() {
        // The byte-wise path delivers one lane at a time. Clearing with the
        // MERGED word would let the high byte's existing bits clear themselves
        // the moment the low byte arrives.
        let mut d = side_effects_ai();
        d.start();
        d.write(0x05);
        d.write(0x0F); // high byte: clears bits 11:8
        d.stop();
        assert_eq!(read_reg(&mut d, 0x05, 2), vec![0xF0, 0xFF]);
    }

    #[test]
    fn on_read_clear_zeroes_the_register_after_the_read() {
        // The master receives the pre-clear value; the next read sees zero.
        for (label, mut d) in [("pointed", side_effects()), ("burst", side_effects_ai())] {
            assert_eq!(read8(&mut d, 0x03), 0x3C, "{label}: first read");
            assert_eq!(read8(&mut d, 0x03), 0x00, "{label}: cleared by the read");
        }
    }

    #[test]
    fn a_register_without_on_read_is_not_cleared_by_reading_it() {
        // The negative control: without the key the value stays put, which is
        // what every descriptor written before this field meant.
        let mut d = side_effects();
        assert_eq!(read8(&mut d, 0x00), 0xF0);
        assert_eq!(read8(&mut d, 0x00), 0xF0);
    }

    #[test]
    fn every_spelling_of_one_to_clear_is_the_same_value() {
        // `one_to_clear`, `write_one_to_clear` and `oneToClear` are aliases of
        // ONE enum value. If they ever became separate variants a datasheet
        // spelled one way would silently do nothing.
        for spelling in ["one_to_clear", "write_one_to_clear", "oneToClear", "w1c"] {
            let yaml = SIDE_EFFECT_FIXTURE
                .replace("on_write: one_to_clear", &format!("on_write: {spelling}"));
            let mut d = GenericI2cDevice::from_yaml(&yaml, 0)
                .unwrap_or_else(|e| panic!("{spelling} must parse: {e}"));
            write8(&mut d, 0x00, 0x30);
            assert_eq!(read8(&mut d, 0x00), 0xC0, "{spelling}");
        }
    }

    // ─── Tier 1: device timers ─────────────────────────────────────────────

    /// A part with its own clock: a free-running sample timer that raises a
    /// data-ready bit, and a one-shot conversion armed by a start bit.
    const TIMER_FIXTURE: &str = r#"
type: test_i2c_timer_fixture
behavior:
  primitive: i2c_device
  timers:
    - name: sample
      period_us: 1000
      start: on_reset
      on_fire:
        - set_bits: { register: STATUS, bits: 0x01 }
    - name: conversion
      after_us: 5000
      start: manual
      start_on_write: { register: CTRL, mask: 0x01 }
      on_fire:
        - set_bits: { register: STATUS, bits: 0x80 }
        - write_value: { register: RESULT, value: 0x2A }
  i2c:
    default_address: 0x41
    registers:
      - { name: STATUS, addr: 0x00, width: 1, endian: be, access: r, reset: 0x00 }
      - { name: CTRL, addr: 0x01, width: 1, endian: be, access: rw, reset: 0x00 }
      - { name: RESULT, addr: 0x02, width: 1, endian: be, access: r, reset: 0x00 }
"#;

    fn timer_dev() -> GenericI2cDevice {
        GenericI2cDevice::from_yaml(TIMER_FIXTURE, 0).unwrap()
    }

    #[test]
    fn a_periodic_timer_does_not_fire_before_its_period() {
        let mut d = timer_dev();
        assert_eq!(read8(&mut d, 0x00), 0x00, "nothing has elapsed");
        d.advance_time_us(999);
        assert_eq!(read8(&mut d, 0x00), 0x00, "one µs short");
        d.advance_time_us(1);
        assert_eq!(read8(&mut d, 0x00), 0x01, "the sample timer fired");
    }

    #[test]
    fn a_manual_timer_stays_idle_until_its_start_write() {
        let mut d = timer_dev();
        d.advance_time_us(1_000_000);
        assert_eq!(read8(&mut d, 0x02), 0x00, "no conversion was ever started");
        assert_eq!(read8(&mut d, 0x00) & 0x80, 0x00);
    }

    #[test]
    fn a_one_shot_timer_fires_once_after_its_delay() {
        let mut d = timer_dev();
        write8(&mut d, 0x01, 0x01); // CTRL start bit
        d.advance_time_us(4_999);
        assert_eq!(read8(&mut d, 0x02), 0x00, "the conversion is not done");
        d.advance_time_us(1);
        assert_eq!(read8(&mut d, 0x02), 0x2A, "write_value landed");
        assert_eq!(read8(&mut d, 0x00) & 0x80, 0x80, "set_bits landed");
        // One-shot: it does not come back on its own.
        d.reg_values.insert("RESULT".into(), 0);
        d.advance_time_us(50_000);
        assert_eq!(read8(&mut d, 0x02), 0x00, "a one-shot must not repeat");
    }

    #[test]
    fn a_start_write_that_leaves_the_mask_clear_does_not_start_the_timer() {
        let mut d = timer_dev();
        write8(&mut d, 0x01, 0x02); // a bit outside start_on_write's mask
        d.advance_time_us(100_000);
        assert_eq!(read8(&mut d, 0x02), 0x00, "the mask is level-triggered");
    }

    #[test]
    fn one_advance_replays_every_period_it_covers() {
        // A late service pass must see the samples that accrued while the CPU
        // was elsewhere, not one merged tick.
        let mut d = timer_dev();
        write8(&mut d, 0x01, 0x01);
        d.advance_time_us(10_000);
        // The one-shot fired at 5 000 and the periodic ten times; both actions
        // are visible in one pass.
        assert_eq!(read8(&mut d, 0x00), 0x81);
        assert_eq!(read8(&mut d, 0x02), 0x2A);
    }

    #[test]
    fn a_device_with_no_timers_is_untouched_by_time() {
        // The short-circuit that keeps every shipped device byte-identical.
        let mut d = reg_dev();
        d.advance_time_us(10_000_000);
        assert_eq!(read_reg(&mut d, 0x00, 2), read_reg(&mut d, 0x00, 2));
    }

    #[test]
    fn malformed_timers_are_rejected_at_load() {
        let cases: &[(&str, &str)] = &[
            (
                "      - { name: t, period_us: 1000, after_us: 10, on_fire: [ { set_bits: { register: STATUS, bits: 1 } } ] }\n",
                "both period_us and after_us",
            ),
            (
                "      - { name: t, on_fire: [ { set_bits: { register: STATUS, bits: 1 } } ] }\n",
                "neither period_us nor after_us",
            ),
            (
                "      - { name: t, period_us: 0, on_fire: [ { set_bits: { register: STATUS, bits: 1 } } ] }\n",
                "zero interval",
            ),
            (
                "      - { name: t, period_us: 10, on_fire: [] }\n",
                "no on_fire actions",
            ),
            (
                "      - { name: t, period_us: 10, on_fire: [ { set_bits: { register: NOPE, bits: 1 } } ] }\n",
                "not a declared register",
            ),
            (
                "      - { name: t, period_us: 10, start_on_write: { register: NOPE }, on_fire: [ { set_bits: { register: STATUS, bits: 1 } } ] }\n",
                "not a declared register",
            ),
        ];
        for (timer, expected) in cases {
            let yaml = format!(
                "type: t\nbehavior:\n  primitive: i2c_device\n  timers:\n{timer}  i2c:\n    default_address: 0x41\n    registers:\n      - {{ name: STATUS, addr: 0x00, width: 1, endian: be, access: r, reset: 0x00 }}\n"
            );
            let err = err_of(GenericI2cDevice::from_yaml(&yaml, 0), "malformed timer");
            assert!(err.contains(expected), "got: {err}\nwanted: {expected}");
        }
    }

    #[test]
    fn a_timer_needs_a_named_register_map() {
        // A command device or a register file has no register names, so a timer
        // there could never do anything. Say so at load.
        let yaml = "type: t\nbehavior:\n  primitive: i2c_device\n  timers:\n    - { name: t, period_us: 10, on_fire: [ { set_bits: { register: STATUS, bits: 1 } } ] }\n  i2c:\n    default_address: 0x41\n    register_file: { size: 8 }\n";
        let err = err_of(
            GenericI2cDevice::from_yaml(yaml, 0),
            "timer without a register map",
        );
        assert!(err.contains("needs a named register map"), "got: {err}");
    }

    // ─── Tier 1: 16-bit pointers and paged writes ──────────────────────────

    const EEPROM_FIXTURE: &str = r#"
type: test_i2c_eeprom_fixture
behavior:
  primitive: i2c_device
  i2c:
    default_address: 0x50
    pointer_width: 2
    write_page: 8
    register_file:
      size: 64
      fill: 0xFF
      pointer_mask: 0xFFFF
      auto_increment: always
"#;

    #[test]
    fn a_two_byte_pointer_takes_the_high_byte_first() {
        let mut d = GenericI2cDevice::from_yaml(EEPROM_FIXTURE, 0).unwrap();
        d.start();
        d.write(0x00);
        d.write(0x05);
        d.write(0xAB);
        d.stop();
        d.start();
        d.write(0x00);
        d.write(0x05);
        d.start();
        assert_eq!(d.read(), 0xAB);
    }

    #[test]
    fn an_unwritten_cell_reads_the_declared_fill() {
        let mut d = GenericI2cDevice::from_yaml(EEPROM_FIXTURE, 0).unwrap();
        d.start();
        d.write(0x00);
        d.write(0x00);
        d.start();
        assert_eq!((0..4).map(|_| d.read()).collect::<Vec<_>>(), vec![0xFF; 4]);
    }

    #[test]
    fn a_sequential_write_wraps_inside_its_page() {
        // Four bytes from 0x06 in an 8-byte page: 0x06, 0x07, then wrap to
        // 0x00, 0x01 — NOT 0x08, 0x09.
        let mut d = GenericI2cDevice::from_yaml(EEPROM_FIXTURE, 0).unwrap();
        d.start();
        d.write(0x00);
        d.write(0x06);
        for b in [1u8, 2, 3, 4] {
            d.write(b);
        }
        d.stop();
        d.start();
        d.write(0x00);
        d.write(0x00);
        d.start();
        let page: Vec<u8> = (0..10).map(|_| d.read()).collect();
        assert_eq!(page[0], 3, "the write wrapped to the start of the page");
        assert_eq!(page[1], 4);
        assert_eq!(page[6], 1);
        assert_eq!(page[7], 2);
        assert_eq!(&page[8..10], &[0xFF, 0xFF], "the next page is untouched");
    }

    #[test]
    fn a_sequential_read_is_not_paged() {
        // The datasheets page WRITES only; a read rolls over the whole array.
        let mut d = GenericI2cDevice::from_yaml(EEPROM_FIXTURE, 0).unwrap();
        d.start();
        d.write(0x00);
        d.write(0x06);
        d.start();
        let out: Vec<u8> = (0..4).map(|_| d.read()).collect();
        assert_eq!(out, vec![0xFF; 4]);
        assert_eq!(d.file_pointer, 0x0A, "the read pointer ran past the page");
    }

    #[test]
    fn a_sixteen_bit_register_address_needs_the_wider_pointer() {
        // A named register above 0xFF with a one-byte pointer could never be
        // selected — rejected at load rather than answering nothing.
        let yaml = "type: t\nbehavior:\n  primitive: i2c_device\n  i2c:\n    default_address: 0x41\n    registers:\n      - { name: FAR, addr: 0x0120, width: 1, endian: be, access: r, reset: 0x01 }\n";
        let err = err_of(
            GenericI2cDevice::from_yaml(yaml, 0),
            "far register, one-byte pointer",
        );
        assert!(err.contains("needs pointer_width: 2"), "got: {err}");
    }

    #[test]
    fn a_named_register_map_can_use_a_two_byte_pointer() {
        let yaml = "type: t\nbehavior:\n  primitive: i2c_device\n  i2c:\n    default_address: 0x41\n    pointer_width: 2\n    registers:\n      - { name: NEAR, addr: 0x0002, width: 1, endian: be, access: r, reset: 0x11 }\n      - { name: FAR, addr: 0x0120, width: 1, endian: be, access: r, reset: 0x22 }\n";
        let mut d = GenericI2cDevice::from_yaml(yaml, 0).unwrap();
        d.start();
        d.write(0x01);
        d.write(0x20);
        d.start();
        assert_eq!(d.read(), 0x22, "the high address byte must select FAR");
        d.stop();
        d.start();
        d.write(0x00);
        d.write(0x02);
        d.start();
        assert_eq!(d.read(), 0x11);
    }

    #[test]
    fn an_unsupported_pointer_width_is_rejected() {
        let yaml = "type: t\nbehavior:\n  primitive: i2c_device\n  i2c:\n    default_address: 0x41\n    pointer_width: 3\n    registers:\n      - { name: A, addr: 0x00, width: 1, endian: be, access: r, reset: 0x01 }\n";
        let err = err_of(GenericI2cDevice::from_yaml(yaml, 0), "pointer_width 3");
        assert!(err.contains("pointer_width 3 unsupported"), "got: {err}");
    }

    /// `stream: true` — a port the auto-increment pointer does not walk past,
    /// in BOTH directions. Proved on a minimal fixture as well as on
    /// `bmi270.yaml`, because a load rule only one shipped file exercises is a
    /// rule nobody has checked.
    #[test]
    fn a_stream_port_holds_the_auto_increment_pointer() {
        let yaml = r#"
type: t
behavior:
  primitive: i2c_device
  i2c:
    default_address: 0x41
    auto_increment: true
    registers:
      - { name: PORT, addr: 0x00, width: 1, endian: be, access: rw, reset: 0x00, stream: true }
      - { name: NEXT, addr: 0x01, width: 1, endian: be, access: rw, reset: 0xEE }
"#;
        let mut d = GenericI2cDevice::from_yaml(yaml, 0).unwrap();
        // Four bytes into the port: NEXT must be untouched, not overwritten by
        // the walk a stepping pointer would take.
        d.start();
        d.write(0x00);
        for b in [0x11u8, 0x22, 0x33, 0x44] {
            d.write(b);
        }
        d.stop();
        d.start();
        d.write(0x01);
        d.start();
        assert_eq!(d.read(), 0xEE, "the burst must not have walked into NEXT");
        d.stop();
        // And a READ of the port serves its own byte for as long as the master
        // clocks: the last write landed, and the cursor never moved.
        d.start();
        d.write(0x00);
        d.start();
        assert_eq!(
            [d.read(), d.read(), d.read()],
            [0x44, 0x44, 0x44],
            "a port is read the same way it is written"
        );
    }

    /// Without the key the SAME burst walks the map — the failure mode the
    /// BMI270's config upload hits, reduced to two registers.
    #[test]
    fn without_stream_the_same_burst_walks_into_the_next_register() {
        let yaml = r#"
type: t
behavior:
  primitive: i2c_device
  i2c:
    default_address: 0x41
    auto_increment: true
    registers:
      - { name: PORT, addr: 0x00, width: 1, endian: be, access: rw, reset: 0x00 }
      - { name: NEXT, addr: 0x01, width: 1, endian: be, access: rw, reset: 0xEE }
"#;
        let mut d = GenericI2cDevice::from_yaml(yaml, 0).unwrap();
        d.start();
        d.write(0x00);
        d.write(0x11);
        d.write(0x22);
        d.stop();
        d.start();
        d.write(0x01);
        d.start();
        assert_eq!(d.read(), 0x22, "the second byte landed on NEXT");
    }

    #[test]
    fn declarative_kit_builds_metadata_from_descriptor() {
        let kit = DeclarativeI2cKit::from_yaml(REGISTER_FIXTURE).unwrap();
        let m = kit.metadata();
        assert_eq!(m.device_type, "test_i2c_fixture");
        assert_eq!(m.inputs.len(), 2);
        assert!(m.inputs.iter().any(|c| c.key == "lux"));
    }
}
