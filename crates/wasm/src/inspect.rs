// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

//! WasmSimulator device-state inspection accessors for the UI: board IO, ADC /
//! SPI / UART device states, display framebuffers, and peripheral listings.
//! A second #[wasm_bindgen] impl block, split out of lib.rs.

use crate::lab_tools;
use crate::*;
use labwired_core::inspect::artifact_format as F;
use serde::Serialize;
use wasm_bindgen::prelude::*;

/// One logic-analyzer channel reference as JS sends it — the FLAT surface
/// shared by [`WasmSimulator::watch_logic_signals`] and
/// [`WasmSimulator::sample_logic_signals`]. One definition, so the two calls
/// cannot drift into accepting different shapes.
///
/// ⚠️ `pin` and `line` are BOTH `#[serde(default)]`, and that is load-bearing.
/// A wire ref carries no `pin` and a pad ref carries no `line`; serde fails the
/// deserialize of the WHOLE `Vec` on one missing required field, so making
/// either mandatory turns a single wire lane into a null answer for every
/// channel beside it. `logic_ref_deserialize_tests` pins this down.
#[derive(serde::Deserialize)]
pub(crate) struct LogicRef {
    pub(crate) kind: String,
    pub(crate) peripheral: String,
    /// Pad refs only; a wire ref omits it.
    #[serde(default)]
    pub(crate) pin: u8,
    /// Wire refs only, by datasheet role name.
    #[serde(default)]
    pub(crate) line: Option<String>,
}

pub(crate) fn motor_states_json(
    snapshots: Vec<labwired_core::bus::MotorSnapshot>,
) -> Vec<serde_json::Value> {
    snapshots
        .into_iter()
        .map(|snapshot| {
            let mut state = serde_json::Map::from_iter([
                ("id".to_owned(), serde_json::json!(snapshot.id)),
                (
                    "kind".to_owned(),
                    serde_json::json!(match snapshot.kind {
                        "dc" => "dc-motor",
                        "bldc" => "bldc-motor",
                        other => other,
                    }),
                ),
                (
                    "position_rad".to_owned(),
                    serde_json::json!(snapshot.position_rad),
                ),
                (
                    "speed_rpm".to_owned(),
                    serde_json::json!(snapshot.speed_rpm),
                ),
                (
                    "torque_nm".to_owned(),
                    serde_json::json!(snapshot.torque_nm),
                ),
                (
                    "current_a".to_owned(),
                    serde_json::json!(snapshot.current_a),
                ),
                (
                    "bus_voltage_v".to_owned(),
                    serde_json::json!(snapshot.bus_voltage_v),
                ),
                (
                    "control_state".to_owned(),
                    serde_json::json!(snapshot.control_state),
                ),
                ("faults".to_owned(), serde_json::json!(snapshot.faults)),
            ]);
            if let Some(coefficient) = snapshot.quadratic_drag_nm_per_rad_s2 {
                state.insert(
                    "quadratic_drag_nm_per_rad_s2".to_owned(),
                    serde_json::json!(coefficient),
                );
            }
            if let Some(coupling) = snapshot.coupling {
                state.insert("coupling".to_owned(), serde_json::json!(coupling));
            }
            // BLDC observations keep a stable browser shape before the first
            // circuit interval and after an integration fault. Missing is not
            // the same contract as an explicitly unobserved (null) quantity.
            if snapshot.kind == "bldc" || snapshot.phase_currents_a.is_some() {
                state.insert(
                    "phase_currents_a".to_owned(),
                    serde_json::json!(snapshot.phase_currents_a),
                );
            }
            if snapshot.kind == "bldc" || snapshot.commutation_sector.is_some() {
                state.insert(
                    "commutation_sector".to_owned(),
                    serde_json::json!(snapshot.commutation_sector),
                );
            }
            serde_json::Value::Object(state)
        })
        .collect()
}

/// Both tri-color e-paper models emit this format. They are interchangeable to
/// a reader on purpose — see [`WasmSimulator::panel_artifact`] and
/// [`labwired_core::bus::SystemBus::device_artifact_at`].
const EPAPER_TRICOLOR: &[&str] = &[F::EPAPER_TRICOLOR_PLANES];

/// Rewrite integers that JavaScript cannot hold exactly as decimal STRINGS.
///
/// `serde_wasm_bindgen` does not truncate a `u64` past 2^53 — it fails the whole
/// serialization, and `to_value(..).unwrap_or(JsValue::NULL)` then hands the UI
/// a silent `null`. `meta.generation` is a 64-bit FNV hash, so it trips this
/// essentially always: `WasmSimulator::inspect` returns `null` for every machine
/// that has a device with an artifact, which is every machine with a panel.
///
/// A string keeps the value exact and keeps it comparable (`!==` is all a
/// change-detector needs), where an `f64` would silently alias two different
/// buffers to one generation and a `BigInt` would make `JSON.stringify` throw.
pub(crate) fn js_safe_meta(meta: &serde_json::Value) -> serde_json::Value {
    const MAX_EXACT: u64 = 1 << 53;
    match meta {
        serde_json::Value::Number(n) => match n.as_u64() {
            Some(v) if v >= MAX_EXACT => serde_json::Value::String(v.to_string()),
            _ => meta.clone(),
        },
        serde_json::Value::Array(items) => {
            serde_json::Value::Array(items.iter().map(js_safe_meta).collect())
        }
        serde_json::Value::Object(map) => serde_json::Value::Object(
            map.iter()
                .map(|(k, v)| (k.clone(), js_safe_meta(v)))
                .collect(),
        ),
        _ => meta.clone(),
    }
}

/// How this crate reads a display: through the ONE device-evidence seam
/// `inspect` walks, never through a downcast chain of its own.
///
/// # What this replaces
///
/// Every `get_*_framebuffer` below used to re-enumerate, by hand, each I²C or
/// SPI controller its panel might hang off — `I2c`, `Esp32c3I2c`, `Esp32s3I2c`
/// for the OLEDs; `Spi`, `Esp32Spi`, `Esp32c3Spi` for the SPI panels — and then
/// downcast every attached device to one concrete model type. That is an N×M
/// matrix maintained by hand in a file far from any model, and the lists did not
/// even agree with each other: the ILI9341 accessor knew about the ESP32-C3 but
/// not the classic ESP32, the SSD1306 accessor knew about neither ESP32 SPI nor
/// the nRF52, and nothing knew about the ESP32-S3's GPSPI. A controller missing
/// from one of those lists did not fail loudly — it rendered a working,
/// actively-painted panel blank, which is exactly how the SH1107 painted a full
/// console in the browser while `inspect` reported no artifact at all.
///
/// [`labwired_core::bus::SystemBus::device_artifact_at`] is the same walk
/// `inspect` uses, so controller coverage stops being a list here and becomes a
/// property of the walk: adding a controller makes every panel readable through
/// it at once, and no panel can be visible to one surface and blind to the
/// other.
///
/// # Two identity models, reconciled deliberately
///
/// The UI addresses a panel by its `board_io` id; the seam addresses a device by
/// where it was FOUND, joining a manifest name on afterwards. Those two need not
/// agree, so only the parts of the binding that are facts about the WIRE are
/// used:
///
/// * `peripheral` and `i2c_address` — the placement — are matched against the
///   placement the walk reports. (The board_io id and the `external_devices:`
///   id are written from one placement by the compiler and are in practice the
///   same string, but nothing here depends on that: the id is only carried
///   through to stamp the artifact it addresses.)
/// * `device_type:` is deliberately NOT consulted. It is the field already
///   known to lie — a binding can say `ssd1680_tricolor_290` for a panel the
///   ESP32 builder attaches as a `Uc8151dTricolor290`, which is why
///   `get_uc8151d_framebuffer` already ignored it. What the device IS comes from
///   `meta.format`, which the model writes next to the buffer it describes.
impl WasmSimulator {
    /// THE door: whatever the display called `device_id` is showing.
    ///
    /// One resolution, tried in the order the two id registries are authoritative:
    ///
    /// 1. **The manifest name.** [`labwired_core::bus::SystemBus::display_artifact`]
    ///    joins the walk to `external_devices:`, so this reaches a display
    ///    however it was bound — I²C slave, SPI panel, a slave behind a bus
    ///    switch, or a bit-banged module that has no controller at all. This is
    ///    the step that was missing: every accessor this replaces started from
    ///    `board_io`, so a display declared only under `external_devices:` had
    ///    no placement to query and painted nothing on every chip, for every
    ///    model.
    /// 2. **The `board_io` placement**, when and only when the manifest join did
    ///    not produce this id — a model attached programmatically rather than
    ///    from a declaration (the ESP32 quirks path) has a synthesized id, and
    ///    the binding still states the wire it is on. Not a parallel system: it
    ///    is a second key into the SAME walk and the SAME
    ///    [`labwired_core::inspect::DeviceEvidence::artifacts`] call.
    fn display_artifact(
        &self,
        device_id: &str,
        include_bytes: bool,
    ) -> Option<labwired_core::inspect::Artifact> {
        let machine = self.machine.as_ref()?;
        let opts = labwired_core::inspect::InspectOpts {
            include_bytes,
            peripheral: None,
        };
        if let Some(found) = machine
            .bus
            .display_artifact_with_extra(device_id, &opts, &mut |f| {
                machine.cpu.for_each_attached_device(f)
            })
        {
            return Some(found);
        }
        let binding = self.board_io.iter().find(|b| b.id == device_id)?;
        machine.bus.device_artifact_at_any(
            &binding.peripheral,
            binding.i2c_address,
            device_id,
            &opts,
        )
    }

    /// The artifact of the display bound to `device_id`, read through the seam.
    ///
    /// Kept for the per-model shims, which pass a `formats` filter so that two
    /// panels on one controller cannot be handed to each other. The door above
    /// needs no such filter: it is keyed by the id the author gave the device.
    fn panel_artifact(
        &self,
        device_id: &str,
        formats: &[&str],
        default_address: Option<u8>,
        include_bytes: bool,
        what: &str,
    ) -> Result<labwired_core::inspect::Artifact, JsValue> {
        // The one door first, so a per-model accessor inherits every route the
        // door can resolve — including the `external_devices:`-only rigs that
        // have no binding at all.
        if let Some(found) = self.display_artifact(device_id, include_bytes) {
            if found
                .meta
                .get("format")
                .and_then(|f| f.as_str())
                .is_some_and(|f| formats.contains(&f))
            {
                return Ok(found);
            }
        }
        // A panic here would throw a JS exception straight out of this wasm
        // frame; JS exceptions do NOT run Rust destructors, so the
        // wasm-bindgen borrow guard would never drop and EVERY later call
        // would fail with "recursive use of an object". Never panic in an
        // accessor — answer neutrally instead.
        let Some(machine) = self.machine.as_ref() else {
            return Err(JsValue::from_str("simulator has no machine loaded"));
        };
        let binding = self
            .board_io
            .iter()
            .find(|b| b.id == device_id)
            .ok_or_else(|| JsValue::from_str(&format!("No board_io binding '{device_id}'")))?;
        // `Some(default)` is an I²C caller saying "this transport is addressed,
        // and here is the address the model defaults to when the manifest left
        // it out". `None` is an SPI caller: chip-selects were never compared.
        let address = default_address.map(|d| binding.i2c_address.unwrap_or(d));
        let opts = labwired_core::inspect::InspectOpts {
            include_bytes,
            peripheral: None,
        };
        machine
            .bus
            .device_artifact_at(&binding.peripheral, address, formats, device_id, &opts)
            .ok_or_else(|| {
                JsValue::from_str(&format!(
                    "{what} device not found on '{}'",
                    binding.peripheral
                ))
            })
    }

    /// The payload half of [`Self::panel_artifact`], for accessors that return
    /// raw pixels.
    fn panel_bytes(
        &self,
        device_id: &str,
        formats: &[&str],
        default_address: Option<u8>,
        what: &str,
    ) -> Result<Box<[u8]>, JsValue> {
        let artifact = self.panel_artifact(device_id, formats, default_address, true, what)?;
        artifact
            .bytes
            .map(Vec::into_boxed_slice)
            .ok_or_else(|| JsValue::from_str(&format!("{what} '{device_id}' reported no payload")))
    }

    /// One `meta` value of the panel's artifact, for accessors that return a
    /// decoded scalar or string rather than pixels. `include_bytes` stays off:
    /// nothing on this path needs the payload.
    fn panel_meta(
        &self,
        device_id: &str,
        formats: &[&str],
        default_address: Option<u8>,
        what: &str,
        key: &str,
    ) -> Result<serde_json::Value, JsValue> {
        let artifact = self.panel_artifact(device_id, formats, default_address, false, what)?;
        artifact
            .meta
            .get(key)
            .cloned()
            .ok_or_else(|| JsValue::from_str(&format!("{what} '{device_id}' reports no '{key}'")))
    }

    /// The e-paper refresh counter the UI polls before re-fetching 9472 bytes.
    /// Both tri-color panels report it under the same `meta` key, so there is
    /// one implementation rather than two that must be kept in step.
    fn refresh_generation(&self, device_id: &str, what: &str) -> Result<u32, JsValue> {
        let value =
            self.panel_meta(device_id, EPAPER_TRICOLOR, None, what, "refresh_generation")?;
        value
            .as_u64()
            .and_then(|v| u32::try_from(v).ok())
            .ok_or_else(|| JsValue::from_str("refresh_generation is not a u32"))
    }
}

#[wasm_bindgen]
impl WasmSimulator {
    /// Legacy LED state query (hardcoded GPIOB pin 5 for backward compat).
    #[wasm_bindgen]
    pub fn get_led_state(&mut self) -> bool {
        let odr = self.machine().bus.read_u32(0x4001080C).unwrap_or(0);
        (odr >> 5) & 1 == 1
    }

    /// Returns the board_io configuration as a JSON array.
    /// Each entry: { id, kind, peripheral, pin, signal, active_high }
    #[wasm_bindgen]
    pub fn get_board_io_config(&self) -> JsValue {
        serde_wasm_bindgen::to_value(&self.board_io).unwrap_or(JsValue::NULL)
    }

    /// Returns the current state of all board_io bindings as a JSON array.
    /// Each entry: { id, active, emission? } — `emission` is the emitted
    /// `#rrggbb` colour for a binding that declares one (black while off).
    /// Uses peripheral snapshot() to read ODR regardless of register layout.
    #[wasm_bindgen]
    pub fn get_board_io_states(&self) -> JsValue {
        // A panic here would throw a JS exception straight out of this wasm
        // frame; JS exceptions do NOT run Rust destructors, so the
        // wasm-bindgen borrow guard would never drop and EVERY later call
        // would fail with "recursive use of an object". Never panic in an
        // accessor — answer neutrally instead.
        let Some(machine) = self.machine.as_ref() else {
            return JsValue::NULL;
        };
        let mut states: Vec<serde_json::Value> = Vec::new();

        for binding in &self.board_io {
            let active = self.read_board_io_state(machine, binding);
            states.push(binding.state_json(active));
        }

        serde_wasm_bindgen::to_value(&states).unwrap_or(JsValue::NULL)
    }

    /// Sample the live level of logic-analyzer channels — the per-frame
    /// readout beside [`watch_logic_signals`]'s captured waveform. It takes
    /// the SAME flat ref surface, both kinds:
    ///
    /// * `{ kind: "gpio", peripheral, pin }` — the chip pad.
    /// * `{ kind: "wire", peripheral, line }` — the peripheral's own line.
    ///
    /// ⚠️ `pin` is `#[serde(default)]` for a reason a test pins down: a wire
    /// ref legitimately carries no `pin`, and a required field made
    /// `from_value` fail for the WHOLE array, so one wire lane silently
    /// blanked the live readout of every pad lane beside it.
    ///
    /// Output mirrors each ref, extended with `value: bool | null` — `null`
    /// when the level is unknown (missing peripheral, out-of-range pin,
    /// unknown line, or a pad handed to a bus controller the GPIO model does
    /// not track) — plus an `error` string on a wire ref that could not
    /// resolve, so a blank lane says why. Cheap enough to call every frame.
    #[wasm_bindgen]
    pub fn sample_logic_signals(&self, refs: JsValue) -> JsValue {
        // A panic here would throw a JS exception straight out of this wasm
        // frame; JS exceptions do NOT run Rust destructors, so the
        // wasm-bindgen borrow guard would never drop and EVERY later call
        // would fail with "recursive use of an object". Never panic in an
        // accessor — answer neutrally instead.
        let Some(machine) = self.machine.as_ref() else {
            return JsValue::NULL;
        };
        let refs: Vec<LogicRef> = match serde_wasm_bindgen::from_value(refs) {
            Ok(r) => r,
            Err(_) => return JsValue::NULL,
        };

        let samples: Vec<serde_json::Value> = refs
            .iter()
            .map(|r| {
                if r.kind == "wire" {
                    let line = r.line.as_deref().unwrap_or("");
                    // Resolve through the same door the watch path uses, so a
                    // live readout and a captured lane cannot disagree.
                    return match machine.resolve_wire_source(&r.peripheral, line) {
                        Ok(source) => serde_json::json!({
                            "kind": "wire",
                            "peripheral": r.peripheral,
                            "line": line,
                            "value": machine.read_logic_level(source),
                        }),
                        Err(err) => serde_json::json!({
                            "kind": "wire",
                            "peripheral": r.peripheral,
                            "line": line,
                            "value": serde_json::Value::Null,
                            "error": err.to_string(),
                        }),
                    };
                }
                let value = if r.kind == "gpio" {
                    machine
                        .bus
                        .find_peripheral_index_by_name(&r.peripheral)
                        .and_then(|idx| machine.bus.peripherals[idx].dev.read_gpio_pad(r.pin))
                } else {
                    None
                };
                serde_json::json!({
                    "kind": r.kind,
                    "peripheral": r.peripheral,
                    "pin": r.pin,
                    "value": value,
                })
            })
            .collect();

        serde_wasm_bindgen::to_value(&samples).unwrap_or(JsValue::NULL)
    }

    /// The whole probeable WIRE surface of this chip: every peripheral that
    /// publishes wire lines, with the exact line names it publishes.
    ///
    /// Returns `[{ peripheral, lines: ["TX", "RX"] }]`, bus order.
    ///
    /// This exists so a probe menu is built from engine truth instead of a
    /// second, hand-maintained copy of the vocabulary. The spellings are not
    /// uniform and are not derivable from the protocol — generic STM32 SPI
    /// publishes `SCK/MOSI/MISO` and NO chip select, RP2040 SPI spells it
    /// `CSn`, ESP GPSPI spells it `CS`. Anything that guesses `"CS"` offers a
    /// lane that cannot resolve on two of those three.
    #[wasm_bindgen]
    pub fn logic_wire_surface(&self) -> JsValue {
        // Never panic in an accessor — see `sample_logic_signals`.
        let Some(machine) = self.machine.as_ref() else {
            return JsValue::NULL;
        };
        let surface: Vec<serde_json::Value> = machine
            .wire_surface()
            .into_iter()
            .map(|(peripheral, lines)| {
                serde_json::json!({ "peripheral": peripheral, "lines": lines })
            })
            .collect();
        serde_wasm_bindgen::to_value(&surface).unwrap_or(JsValue::NULL)
    }

    /// Arm deterministic, in-engine logic-analyzer capture. TWO channel kinds,
    /// one capture layer — same ring, same cursor, same [`read_logic_edges`],
    /// same decoders. The ref surface is FLAT:
    ///
    /// * `{ kind: "gpio", peripheral, pin }` — a chip PAD. Reads what a probe
    ///   clipped to that pin would see and nothing else. An unmuxed pad reads
    ///   the GPIO output latch and draws a flat line; it NEVER falls back to
    ///   the owning peripheral's wire, because a pad probe that quietly showed
    ///   bus traffic on a pin no bus reaches would hide the commonest serial
    ///   bring-up bug there is.
    /// * `{ kind: "wire", peripheral, line }` — a peripheral's OWN line, by
    ///   name: `{ kind: "wire", peripheral: "usart2", line: "TX" }`. Line names
    ///   are the datasheet role labels (`"TX"`/`"RX"`, `"SCL"`/`"SDA"`,
    ///   `"SCK"`/`"MOSI"`/…), matched ignoring case. Independent of pad muxing,
    ///   of alternate-function tables, and of which instances a family's pad
    ///   table happens to cover.
    ///
    /// Each ref is resolved ONCE here (to a peripheral index plus a pin or a
    /// line index) so the in-loop sampling path never does a string lookup.
    /// An unresolvable ref gets `value: null`, an `error` string saying why,
    /// and is never sampled — it is not silently dropped and never falls
    /// through to channel zero. Installing a watch set resets the capture ring
    /// and cursor.
    ///
    /// Returns the initial state as `[{ ...ref, ch, value }]` where `ch` is the
    /// channel index used in edge records (the ref's position) and `value` is
    /// the current level (`bool | null`). A `gpio` row carries `pin`, a `wire`
    /// row carries `line`. Poll new edges with [`read_logic_edges`]. Pass an
    /// empty array to disarm capture.
    #[wasm_bindgen]
    pub fn watch_logic_signals(&mut self, refs: JsValue) -> JsValue {
        self.record(lab_tools::Op::WatchLogic(
            serde_wasm_bindgen::from_value(refs.clone()).unwrap_or(serde_json::Value::Null),
        ));
        let refs: Vec<LogicRef> = match serde_wasm_bindgen::from_value(refs) {
            Ok(r) => r,
            Err(_) => return JsValue::NULL,
        };

        // A panic here would throw a JS exception straight out of this wasm
        // frame; JS exceptions do NOT run Rust destructors, so the
        // wasm-bindgen borrow guard would never drop and EVERY later call
        // would fail with "recursive use of an object". Never panic in an
        // accessor — answer neutrally instead.
        let Some(machine) = self.machine.as_mut() else {
            return JsValue::NULL;
        };
        let mut errors: Vec<Option<String>> = vec![None; refs.len()];
        let mut resolved: Vec<Option<labwired_core::logic_capture::LogicSource>> =
            Vec::with_capacity(refs.len());
        for (ch, r) in refs.iter().enumerate() {
            let source = match r.kind.as_str() {
                "gpio" => match machine.bus.find_peripheral_index_by_name(&r.peripheral) {
                    Some(idx) => Some(labwired_core::logic_capture::LogicSource::pad(idx, r.pin)),
                    None => {
                        errors[ch] = Some(
                            labwired_core::logic_capture::LogicRefError::UnknownPeripheral {
                                peripheral: r.peripheral.clone(),
                            }
                            .to_string(),
                        );
                        None
                    }
                },
                "wire" => {
                    match machine
                        .resolve_wire_source(&r.peripheral, r.line.as_deref().unwrap_or(""))
                    {
                        Ok(source) => Some(source),
                        Err(err) => {
                            errors[ch] = Some(err.to_string());
                            None
                        }
                    }
                }
                other => {
                    errors[ch] = Some(
                        labwired_core::logic_capture::LogicRefError::UnknownKind {
                            kind: other.to_string(),
                        }
                        .to_string(),
                    );
                    None
                }
            };
            resolved.push(source);
        }

        let initial = machine.logic_watch(&resolved);

        let out: Vec<serde_json::Value> = refs
            .iter()
            .zip(initial)
            .enumerate()
            .map(|(ch, (r, value))| {
                // A gpio row keeps the EXACT shape it has always had, key for
                // key, so nothing that already reads this surface has to know
                // wire channels exist.
                let mut row = serde_json::Map::new();
                row.insert("kind".into(), serde_json::json!(r.kind));
                row.insert("peripheral".into(), serde_json::json!(r.peripheral));
                if r.kind == "wire" {
                    row.insert("line".into(), serde_json::json!(r.line));
                } else {
                    row.insert("pin".into(), serde_json::json!(r.pin));
                }
                row.insert("ch".into(), serde_json::json!(ch));
                row.insert("value".into(), serde_json::json!(value));
                if let Some(error) = &errors[ch] {
                    row.insert("error".into(), serde_json::json!(error));
                }
                serde_json::Value::Object(row)
            })
            .collect();

        serde_wasm_bindgen::to_value(&out).unwrap_or(JsValue::NULL)
    }

    /// Read logic edges captured since `cursor`. Pass `0` right after
    /// [`watch_logic_signals`], then pass back the returned `cursor` to
    /// acknowledge those retained edges and receive only newer ones.
    ///
    /// Returns `{ cursor, dropped, nowCycle, edges: [{ ch, cycle, value }] }`:
    /// - `cursor` — monotonic edge sequence number to pass back next time.
    /// - `dropped` — edges lost to ring-buffer overflow since the watch armed.
    /// - `nowCycle` — current engine cycle, to extend flat traces to "now".
    /// - `edges` — transitions oldest-first; `cycle` is the engine cycle.
    ///
    /// Cycles are emitted as JS numbers (f64), matching the sub-2^53 engine
    /// cycle counts the playground runs to.
    #[wasm_bindgen]
    pub fn read_logic_edges(&mut self, cursor: f64) -> JsValue {
        self.record(lab_tools::Op::ReadLogicEdges(cursor));
        // A panic here would throw a JS exception straight out of this wasm
        // frame; JS exceptions do NOT run Rust destructors, so the
        // wasm-bindgen borrow guard would never drop and EVERY later call
        // would fail with "recursive use of an object". Never panic in an
        // accessor — answer neutrally instead.
        let Some(machine) = self.machine.as_mut() else {
            return JsValue::NULL;
        };
        let batch = machine.logic_stream_edges(cursor as u64);
        let edges: Vec<serde_json::Value> = batch
            .edges
            .iter()
            .map(|e| {
                serde_json::json!({
                    "ch": e.ch,
                    "cycle": e.cycle as f64,
                    "value": e.value,
                })
            })
            .collect();
        let out = serde_json::json!({
            "cursor": batch.cursor as f64,
            "dropped": batch.dropped as f64,
            "nowCycle": machine.logic_now_cycle() as f64,
            "edges": edges,
        });
        serde_wasm_bindgen::to_value(&out).unwrap_or(JsValue::NULL)
    }

    /// Read FOUR-STATE pad transitions captured since `cursor` — the
    /// high-Z / contention companion of [`read_logic_edges`], on its own
    /// cursor space.
    ///
    /// Returns `{ cursor, dropped, initial: [state|null per ch], edges:
    /// [{ ch, cycle, state }] }` where `state` is `"0"`, `"1"`, `"z"`
    /// (nothing drives the pad: an undriven input, a released open-drain
    /// line) or `"x"` (the MCU output fights an external driver). A channel
    /// whose pad model has not reported drive starts with `initial: null`.
    /// A later explicit drive report starts its state edges at that cycle;
    /// a never-known channel keeps no state edges. No initial state is guessed.
    /// `read_logic_edges` is unchanged: its boolean
    /// `value` is what the pad reads, so every existing consumer keeps working.
    #[wasm_bindgen]
    pub fn read_logic_states(&mut self, cursor: f64) -> Result<JsValue, JsValue> {
        let Some(machine) = self.machine.as_mut() else {
            return Err(JsValue::from_str("read_logic_states: no machine is loaded"));
        };
        let batch = machine.logic_read_states(cursor as u64);
        let initial: Vec<Option<String>> = machine
            .logic_initial_states()
            .iter()
            .map(|s| s.map(|s| s.as_char().to_string()))
            .collect();
        let edges: Vec<serde_json::Value> = batch
            .edges
            .iter()
            .map(|e| {
                serde_json::json!({
                    "ch": e.ch,
                    "cycle": e.cycle as f64,
                    "state": e.state.as_char().to_string(),
                })
            })
            .collect();
        let out = serde_json::json!({
            "cursor": batch.cursor as f64,
            "dropped": batch.dropped as f64,
            "nowCycle": machine.logic_now_cycle() as f64,
            "initial": initial,
            "edges": edges,
        });
        serde_wasm_bindgen::to_value(&out)
            .map_err(|e| JsValue::from_str(&format!("read_logic_states: {e}")))
    }

    /// Resolve the signal routing of GPIO pads for the logic analyzer — the
    /// engine's honest answer to "what is this pad wired to?", replacing UI-side
    /// pin-NAME regex guessing.
    ///
    /// Input: `[{ kind: "gpio", peripheral, pin }]`.
    /// Output: the same refs each extended with:
    ///   * `mode`: `"input" | "output" | "af" | "analog" | "unknown"` — derived
    ///     from the same register truth `read_gpio_pad` reads (STM32 F1 CRL/CRH,
    ///     V2 MODER+AFR, ESP32-family GPIO-matrix ENABLE + FUNCn_OUT_SEL, nRF52
    ///     DIR, Kinetis PDDR). `"unknown"` where a family cannot say.
    ///   * `func`: best-effort signal NAME (`"I2CEXT0_SDA"`, `"FSPICLK"`,
    ///     `"AF4"`, …) or `null` — never a guess.
    #[wasm_bindgen]
    pub fn pin_routing(&self, refs: JsValue) -> JsValue {
        #[derive(serde::Deserialize)]
        struct Ref {
            kind: String,
            peripheral: String,
            pin: u8,
        }

        // A panic here would throw a JS exception straight out of this wasm
        // frame; JS exceptions do NOT run Rust destructors, so the
        // wasm-bindgen borrow guard would never drop and EVERY later call
        // would fail with "recursive use of an object". Never panic in an
        // accessor — answer neutrally instead.
        let Some(machine) = self.machine.as_ref() else {
            return JsValue::NULL;
        };
        let refs: Vec<Ref> = match serde_wasm_bindgen::from_value(refs) {
            Ok(r) => r,
            Err(_) => return JsValue::NULL,
        };

        let out: Vec<serde_json::Value> = refs
            .iter()
            .map(|r| {
                let routing = if r.kind == "gpio" {
                    machine
                        .bus
                        .find_peripheral_index_by_name(&r.peripheral)
                        .and_then(|idx| machine.bus.peripherals[idx].dev.gpio_routing(r.pin))
                } else {
                    None
                };
                let (mode, func) = match routing {
                    Some(rt) => (
                        serde_json::to_value(rt.mode)
                            .unwrap_or_else(|_| serde_json::Value::String("unknown".into())),
                        rt.func
                            .map(serde_json::Value::String)
                            .unwrap_or(serde_json::Value::Null),
                    ),
                    None => (
                        serde_json::Value::String("unknown".into()),
                        serde_json::Value::Null,
                    ),
                };
                serde_json::json!({
                    "kind": r.kind,
                    "peripheral": r.peripheral,
                    "pin": r.pin,
                    "mode": mode,
                    "func": func,
                })
            })
            .collect();

        serde_wasm_bindgen::to_value(&out).unwrap_or(JsValue::NULL)
    }

    /// Get a peripheral's full state snapshot as JSON.
    #[wasm_bindgen]
    pub fn get_peripheral_snapshot(&self, name: &str) -> JsValue {
        // A panic here would throw a JS exception straight out of this wasm
        // frame; JS exceptions do NOT run Rust destructors, so the
        // wasm-bindgen borrow guard would never drop and EVERY later call
        // would fail with "recursive use of an object". Never panic in an
        // accessor — answer neutrally instead.
        let Some(machine) = self.machine.as_ref() else {
            return JsValue::NULL;
        };
        if let Some(idx) = machine.bus.find_peripheral_index_by_name(name) {
            let snapshot = machine.bus.peripherals[idx].dev.snapshot();
            serde_wasm_bindgen::to_value(&snapshot).unwrap_or(JsValue::NULL)
        } else {
            JsValue::NULL
        }
    }

    /// Read back NTC thermistor state from `external_devices` + live analog kit.
    ///
    /// Returns `[{ id, kind: "ntc-thermistor", divider_mv, adc_count }]`.
    /// Identity is the external_devices id (no board_io twin).
    #[wasm_bindgen]
    pub fn get_adc_device_states(&self) -> JsValue {
        use labwired_core::peripherals::adc::Adc;

        // A panic here would throw a JS exception straight out of this wasm
        // frame; JS exceptions do NOT run Rust destructors, so the
        // wasm-bindgen borrow guard would never drop and EVERY later call
        // would fail with "recursive use of an object". Never panic in an
        // accessor — answer neutrally instead.
        let Some(machine) = self.machine.as_ref() else {
            return JsValue::NULL;
        };
        let bus = &machine.bus;
        let mut states: Vec<serde_json::Value> = Vec::new();

        for decl in &bus.external_device_decls {
            if decl.device_type != "ntc-thermistor" {
                continue;
            }
            // Live kit model (AnalogSource) stamped with the external_devices id.
            let Some(src) = bus
                .analog_inputs
                .iter()
                .find(|a| a.source.component_id() == Some(decl.id.as_str()))
            else {
                continue;
            };
            let mv = src.source.output_mv();
            let adc_count = bus
                .find_peripheral_index_by_name(&decl.connection)
                .and_then(|idx| {
                    bus.peripherals[idx]
                        .dev
                        .as_any()
                        .and_then(|a| a.downcast_ref::<Adc>())
                        .map(|adc| adc.dr as u16)
                })
                .unwrap_or_else(|| ((u32::from(mv) * 4095) / 3300) as u16);
            states.push(serde_json::json!({
                "id": decl.id,
                "kind": "ntc-thermistor",
                "divider_mv": mv,
                "adc_count": adc_count,
            }));
        }

        serde_wasm_bindgen::to_value(&states).unwrap_or(JsValue::NULL)
    }

    /// Returns analog state for ADC and PWM board_io bindings.
    #[wasm_bindgen]
    pub fn get_board_io_analog_states(&self) -> JsValue {
        // A panic here would throw a JS exception straight out of this wasm
        // frame; JS exceptions do NOT run Rust destructors, so the
        // wasm-bindgen borrow guard would never drop and EVERY later call
        // would fail with "recursive use of an object". Never panic in an
        // accessor — answer neutrally instead.
        let Some(machine) = self.machine.as_ref() else {
            return JsValue::NULL;
        };
        let mut states: Vec<serde_json::Value> = Vec::new();

        for binding in &self.board_io {
            match binding.kind {
                BoardIoKind::AdcInput => {
                    if let Some(idx) = machine
                        .bus
                        .find_peripheral_index_by_name(&binding.peripheral)
                    {
                        let snap = machine.bus.peripherals[idx].dev.snapshot();
                        let dr = snap["dr"].as_u64().unwrap_or(0);
                        states.push(serde_json::json!({
                            "id": binding.id,
                            "kind": "adc_input",
                            "value": dr,
                        }));
                    }
                }
                BoardIoKind::PwmOutput => {
                    let active = self.read_board_io_state(machine, binding);
                    states.push(serde_json::json!({
                        "id": binding.id,
                        "kind": "pwm_output",
                        "active": active,
                    }));
                }
                _ => {}
            }
        }

        serde_wasm_bindgen::to_value(&states).unwrap_or(JsValue::NULL)
    }

    /// Live actuator state for canvas animation.
    ///
    /// Returns servo states, steppers, then configured motor-plant states.
    /// - hobby servos (`kind: "servo"`) export shaft `angle` in degrees
    /// - steppers (`kind` = YAML type, e.g. `nema17` / `a4988`) export
    ///   shaft `angle` in degrees plus signed `steps`
    /// - `dc-motor` exports scalar `current_a`
    /// - `bldc-motor` exports DC-bus `current_a`, `phase_currents_a`, and
    ///   `commutation_sector`
    ///
    /// Servo `active`, `angle` and `pulse_us` retain the last modeled command.
    /// `source_status` is a snapshot of modeled source configuration, not
    /// freshness, servo power, physical output or a reset-fresh observation.
    /// Ids match the diagram part id / external_devices id so the UI maps
    /// straight onto `boardIoStates[partId]`.
    #[wasm_bindgen]
    pub fn get_actuator_states(&self) -> JsValue {
        // A panic here would throw a JS exception straight out of this wasm
        // frame; JS exceptions do NOT run Rust destructors, so the
        // wasm-bindgen borrow guard would never drop and EVERY later call
        // would fail with "recursive use of an object". Never panic in an
        // accessor — answer neutrally instead.
        let Some(machine) = self.machine.as_ref() else {
            return JsValue::NULL;
        };
        let mut states: Vec<serde_json::Value> = Vec::new();

        machine.bus.sync_pwm_sourced_servos();
        for servo in machine
            .bus
            .observed_of::<labwired_core::peripherals::components::declarative_pwm_servo::Servo>()
        {
            let id = servo.id();
            if id.is_empty() {
                continue;
            }
            states.push(serde_json::json!({
                "id": id,
                "kind": "servo",
                "angle": servo.angle_degrees() as f64,
                "active": servo.is_commanded(),
                "pulse_us": servo.pulse_us() as f64,
                "source_status": machine.bus.modeled_servo_source_status(servo).as_str(),
            }));
        }
        for stepper in machine
            .bus
            .observed_of::<labwired_core::peripherals::components::declarative_stepper::DeclarativeStepper>(
        ) {
            let id = stepper.id();
            if id.is_empty() {
                continue;
            }
            // Capture fields before the JSON object so string keys sit more than
            // two lines away from device_type() — the device-identity scan
            // treats nearby literals as board_io type keys.
            let kind = stepper.kind().to_string();
            let angle = stepper.angle_degrees_f64();
            let steps = stepper.steps();
            let active = stepper.is_enabled();
            states.push(serde_json::json!({
                "id": id,
                "kind": kind,
                "angle": angle,
                "steps": steps,
                "active": active,
            }));
        }
        // DC/BLDC only — steppers are emitted above (motor_snapshots also
        // folds them for prove evidence, but their actuator shape is angle/steps).
        let dc_bldc: Vec<_> = machine
            .bus
            .motor_snapshots()
            .into_iter()
            .filter(|s| s.kind != labwired_core::bus::STEPPER_SNAPSHOT_KIND)
            .collect();
        states.extend(motor_states_json(dc_bldc));

        states
            .serialize(&serde_wasm_bindgen::Serializer::json_compatible())
            .unwrap_or(JsValue::NULL)
    }

    /// **THE door.** Whatever the display called `device_id` is showing — any
    /// model, any transport, any chip, however it was bound.
    ///
    /// Returns `null` when there is no such display, otherwise:
    ///
    /// ```text
    /// { id, kind, format, width, height, bytes, text, meta }
    /// ```
    ///
    /// * `kind` — `"framebuffer"` (packed pixels) or `"text_display"` (decoded
    ///   characters). Between them, every way this engine has of saying "a human
    ///   can see this".
    /// * `format` — how `bytes` are packed (`"rgb565_be"`, `"ssd1306_page"`,
    ///   `"epaper_tricolor_1bpp_planes"`, …).
    /// * `width` / `height` — the panel's own geometry, in pixels (or in
    ///   characters, for a text display), `null` when the model reports none.
    /// * `bytes` — the payload, present only when `include_bytes`.
    /// * `text` — the decoded string, for a `text_display`.
    /// * `meta` — everything else the model chose to report (ink counts, power
    ///   state, `generation`, `refresh_generation`), so a caller can poll for
    ///   change without pulling pixels.
    ///
    /// **Geometry and packing are DATA, deliberately.** The accessors this
    /// replaces carried them as prose in a doc comment — "153,600 bytes =
    /// 240×320×2, big-endian RGB565" — which is lore that lives in the reader.
    /// A model that arrives tomorrow cannot put anything into last year's doc
    /// comment, so every new panel needed a new accessor AND a new renderer
    /// branch before it could show a single pixel. Here a caller can paint a
    /// display it has never heard of, and a new model is renderable the day its
    /// own `artifacts()` lands.
    ///
    /// `generation` is stringified: it is a 64-bit FNV hash, and a `u64` past
    /// 2^53 makes `serde_wasm_bindgen` refuse the WHOLE payload. That is not
    /// hypothetical — it is why [`Self::inspect`] currently returns `null` for
    /// every machine that has a device with an artifact.
    #[wasm_bindgen]
    pub fn get_display(&self, device_id: &str, include_bytes: bool) -> JsValue {
        let Some(artifact) = self.display_artifact(device_id, include_bytes) else {
            return JsValue::NULL;
        };
        let meta = js_safe_meta(&artifact.meta);
        let out = serde_json::json!({
            "id": artifact.id,
            "kind": artifact.kind,
            "format": meta.get("format").cloned().unwrap_or(serde_json::Value::Null),
            "width": meta.get("w").cloned().unwrap_or(serde_json::Value::Null),
            "height": meta.get("h").cloned().unwrap_or(serde_json::Value::Null),
            "text": meta.get("text").cloned().unwrap_or(serde_json::Value::Null),
            "bytes": artifact.bytes,
            "meta": meta,
        });
        serde_wasm_bindgen::to_value(&out).unwrap_or(JsValue::NULL)
    }

    /// Return the SSD1306 GDDRAM framebuffer for the device identified by `device_id`.
    ///
    /// Returns a 1024-byte `Uint8Array` (128 columns × 8 pages, page-major) for
    /// the 128×64 panel. Both SSD1306 form factors surface through this one
    /// accessor: the framebuffer length (1024 vs 512 bytes) is what tells the
    /// renderer the panel height, so one readback path serves both.
    /// Returns a JS error if the device is not found.
    #[wasm_bindgen]
    pub fn get_ssd1306_framebuffer(&self, device_id: &str) -> Result<Box<[u8]>, JsValue> {
        self.panel_bytes(device_id, &[F::SSD1306_PAGE], Some(0x3C), "SSD1306")
    }

    /// Return the visible text of the LCD1602 identified by `device_id`.
    ///
    /// Returns exactly 32 characters — row 0 then row 1, no separator — so the
    /// caller slices `[0..16]` and `[16..32]`. A display the firmware has not
    /// switched on reads as all spaces, matching the dark panel.
    /// Returns a JS error if the device is not found.
    ///
    /// The panel's evidence carries this text in `meta.text`, so this reads the
    /// same string the CLI and `inspect` print rather than a second decode.
    /// The default address matches the kit's own: 0x27, the PCF8574T backpack.
    #[wasm_bindgen]
    pub fn get_lcd1602_text(&self, device_id: &str) -> Result<String, JsValue> {
        let text = self.panel_meta(
            device_id,
            &[F::HD44780_DDRAM],
            Some(0x27),
            "LCD1602",
            "text",
        )?;
        text.as_str()
            .map(str::to_string)
            .ok_or_else(|| JsValue::from_str("LCD1602 text is not a string"))
    }

    /// Return the SH1107 GDDRAM framebuffer for the device identified by `device_id`.
    ///
    /// Returns a 2048-byte `Uint8Array` (128 columns × 16 pages, page-major) — the
    /// same bit layout as the SSD1306, just twice as tall (128 rows).
    /// Returns a JS error if the device is not found.
    #[wasm_bindgen]
    pub fn get_sh1107_framebuffer(&self, device_id: &str) -> Result<Box<[u8]>, JsValue> {
        self.panel_bytes(device_id, &[F::SH1107_PAGE], Some(0x3C), "SH1107")
    }

    /// Return the ILI9341 RGB565 framebuffer for the device identified by `device_id`.
    ///
    /// Returns a 153,600-byte `Uint8Array` (240×320 pixels × 2 bytes, row-major, big-endian RGB565).
    /// Returns a JS error if the device is not found.
    #[wasm_bindgen]
    pub fn get_ili9341_framebuffer(&self, device_id: &str) -> Result<Box<[u8]>, JsValue> {
        self.panel_bytes(device_id, &[F::RGB565_BE], None, "ILI9341")
    }

    /// Return the PCD8544 (Nokia 5110) framebuffer for the device identified
    /// by `device_id`.
    ///
    /// Returns 504 bytes: 84 columns × 6 banks, bank-major. Pixel (x, y) is
    /// bit `(y % 8)` of byte `[(y / 8) * 84 + x]` (1 = on/dark).
    #[wasm_bindgen]
    pub fn get_pcd8544_framebuffer(&self, device_id: &str) -> Result<Box<[u8]>, JsValue> {
        self.panel_bytes(device_id, &[F::PCD8544_BANK], None, "PCD8544")
    }

    /// Return the decoded four-character text currently latched into a TM1637
    /// 4-digit display.
    ///
    /// Read through the SAME artifact door every other panel uses. It used to
    /// reach into `machine.bus.tm1637` — a typed field that existed only
    /// because a GPIO-bound display had nowhere else to live. The display is
    /// now one `BusResidentDevice` among many and reports through
    /// `BusResidentDevice::evidence`, so this accessor cannot tell it apart
    /// from an OLED except by the `format` it filters on.
    #[wasm_bindgen]
    pub fn get_tm1637_text(&self, device_id: &str) -> Result<String, JsValue> {
        // A panic here would throw a JS exception straight out of this wasm
        // frame; JS exceptions do NOT run Rust destructors, so the
        // wasm-bindgen borrow guard would never drop and EVERY later call
        // would fail with "recursive use of an object". Never panic in an
        // accessor — answer neutrally instead.
        let artifact = self.panel_artifact(device_id, &[F::TM1637_GRID], None, false, "TM1637")?;
        let meta = &artifact.meta;
        let str_of = |k: &str| meta.get(k).and_then(|v| v.as_str()).unwrap_or("");
        let bool_of = |k: &str| meta.get(k).and_then(serde_json::Value::as_bool) == Some(true);
        let mut text = str_of("text").to_string();
        if bool_of("colon") && text.len() >= 2 {
            text.insert(2, ':');
        }
        if !bool_of("display_on") {
            text.clear();
        }
        Ok(text)
    }

    /// Return the character shown on the direct-drive 7-segment digit
    /// identified by `device_id`.
    ///
    /// Returns the single decoded character, with `'.'`
    /// appended when the decimal point is lit — so a blank digit is `" "`,
    /// a lit `0` is `"0"`, and `0` with the dp is `"0."`. An unrecognised
    /// segment pattern decodes to `"?"` rather than silently blanking.
    ///
    /// The lit-segment mask is polarity-normalised by the model (COM low =
    /// common cathode, COM high = common anode), so the text reads the same
    /// either way it is wired. Like the TM1637 above, this now reads the
    /// artifact rather than a typed bus field.
    #[wasm_bindgen]
    pub fn get_seven_segment_text(&self, device_id: &str) -> Result<String, JsValue> {
        let artifact = self.panel_artifact(
            device_id,
            &[F::SEVEN_SEGMENT_MASK],
            None,
            false,
            "7-segment",
        )?;
        let meta = &artifact.meta;
        let mut text = meta
            .get("text")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        if meta
            .get("decimal_point")
            .and_then(serde_json::Value::as_bool)
            == Some(true)
        {
            text.push('.');
        }
        Ok(text)
    }

    /// Return the SSD1680 tri-color e-paper framebuffer for the device identified by `device_id`.
    ///
    /// Returns a 9472-byte `Uint8Array`: first 4736 bytes are the black plane
    /// (1 = white / 0 = black), next 4736 bytes are the red plane on the wire
    /// (1 = no-red / 0 = red — see GxEPD2 inversion in writeImage). Row-major,
    /// 128 pixels wide / 296 tall native, MSB-first packing within each byte.
    /// Returns a JS error if the device is not found.
    #[wasm_bindgen]
    pub fn get_ssd1680_framebuffer(&self, device_id: &str) -> Result<Box<[u8]>, JsValue> {
        self.panel_bytes(device_id, EPAPER_TRICOLOR, None, "SSD1680")
    }

    /// Cheap accessor returning just the SSD1680 refresh-generation counter.
    /// UI uses this to decide whether to re-fetch the (larger) framebuffer.
    #[wasm_bindgen]
    pub fn get_ssd1680_refresh_generation(&self, device_id: &str) -> Result<u32, JsValue> {
        self.refresh_generation(device_id, "SSD1680")
    }

    /// Same shape as [`Self::get_ssd1680_framebuffer`], kept as a separate name
    /// because the UI selects an accessor by the diagram part's type.
    ///
    /// It resolves to the SAME query: a tri-color e-paper on the bound
    /// controller, whichever of the two controller models the builder attached.
    /// That is not a shortcut — it is the honest reading of a `board_io`
    /// `device_type:` that says `ssd1680_tricolor_290` for a panel the ESP32
    /// builder attaches as a `Uc8151dTricolor290`. This accessor already ignored
    /// the declared type for exactly that reason; now its twin does too, so a
    /// lab can no longer render blank purely because the UI picked the accessor
    /// named after the type string rather than the one named after the model.
    #[wasm_bindgen]
    pub fn get_uc8151d_framebuffer(&self, device_id: &str) -> Result<Box<[u8]>, JsValue> {
        self.panel_bytes(device_id, EPAPER_TRICOLOR, None, "UC8151D")
    }

    /// Cheap accessor returning just the UC8151D refresh-generation counter.
    #[wasm_bindgen]
    pub fn get_uc8151d_refresh_generation(&self, device_id: &str) -> Result<u32, JsValue> {
        self.refresh_generation(device_id, "UC8151D")
    }

    /// Return the MAX7219 LED-matrix framebuffer for the device identified by `device_id`.
    ///
    /// Returns an 8-byte `Uint8Array`: one byte per matrix row, row 0 first,
    /// bit 7 = the leftmost column (`SEG A` on the driver). The bytes already
    /// account for shutdown (all zero) and display test (all `0xFF`), so the
    /// renderer can paint them directly.
    /// Returns a JS error if the device is not found.
    #[wasm_bindgen]
    pub fn get_led_matrix_framebuffer(&self, device_id: &str) -> Result<Box<[u8]>, JsValue> {
        self.panel_bytes(device_id, &[F::MAX7219_ROWS], None, "MAX7219")
    }

    /// Read back the current state of each SPI sensor declared in `board_io`.
    /// Returns `[{ id, kind: "max31855", tc_c, internal_c }, ...]`.
    #[wasm_bindgen]
    pub fn get_spi_device_states(&self) -> JsValue {
        // A panic here would throw a JS exception straight out of this wasm
        // frame; JS exceptions do NOT run Rust destructors, so the
        // wasm-bindgen borrow guard would never drop and EVERY later call
        // would fail with "recursive use of an object". Never panic in an
        // accessor — answer neutrally instead.
        let Some(machine) = self.machine.as_ref() else {
            return JsValue::NULL;
        };
        let mut states: Vec<serde_json::Value> = Vec::new();

        for binding in &self.board_io {
            let device_type = match binding.device_type.as_deref() {
                Some(t) if t == "max31855" => t,
                _ => continue,
            };
            let Some(idx) = machine
                .bus
                .find_peripheral_index_by_name(&binding.peripheral)
            else {
                continue;
            };
            let Some(any) = machine.bus.peripherals[idx].dev.as_any() else {
                continue;
            };
            let Some(spi) = any.downcast_ref::<labwired_core::peripherals::spi::Spi>() else {
                continue;
            };

            if device_type == "max31855" {
                for device in &spi.attached_devices {
                    let Some(any) = device.as_any() else {
                        continue;
                    };
                    // The MAX31855 is a declarative kit backed by
                    // `GenericSpiDevice`; the hand-written concrete type was
                    // removed in MT5b.
                    if let Some(gen) = any
                        .downcast_ref::<labwired_core::peripherals::components::GenericSpiDevice>()
                    {
                        if let (Some(tc_c), Some(internal_c)) =
                            (gen.input_value("temperature"), gen.input_value("internal"))
                        {
                            states.push(serde_json::json!({
                                "id": binding.id,
                                "kind": "max31855",
                                "tc_c": tc_c,
                                "internal_c": internal_c,
                            }));
                            break;
                        }
                        continue;
                    }
                }
            }
        }

        serde_wasm_bindgen::to_value(&states).unwrap_or(JsValue::NULL)
    }

    /// Read back the current state of all NEO-6M GPS devices declared in `board_io`.
    /// Returns `[{ id, kind: "neo6m-gps", lat, lon, has_fix }]`.
    #[wasm_bindgen]
    pub fn get_uart_device_states(&self) -> JsValue {
        // A panic here would throw a JS exception straight out of this wasm
        // frame; JS exceptions do NOT run Rust destructors, so the
        // wasm-bindgen borrow guard would never drop and EVERY later call
        // would fail with "recursive use of an object". Never panic in an
        // accessor — answer neutrally instead.
        let Some(machine) = self.machine.as_ref() else {
            return JsValue::NULL;
        };
        let mut states: Vec<serde_json::Value> = Vec::new();

        for binding in &self.board_io {
            let device_type = match binding.device_type.as_deref() {
                Some(t) if t == "neo6m-gps" => t,
                _ => continue,
            };
            let Some(idx) = machine
                .bus
                .find_peripheral_index_by_name(&binding.peripheral)
            else {
                continue;
            };
            let Some(any) = machine.bus.peripherals[idx].dev.as_any() else {
                continue;
            };
            let Some(uart) = any.downcast_ref::<labwired_core::peripherals::uart::Uart>() else {
                continue;
            };

            if device_type == "neo6m-gps" {
                for stream in &uart.attached_streams {
                    // ⚠️ ONE downcast, to the ENGINE's declarative stream
                    // device, not to a concrete part model. The NEO-6M is a
                    // `configs/devices/neo6m-gps.yaml` descriptor now, and
                    // `lat` / `lon` / `fix` are its declared stimulus channels
                    // — so this reads the same slots `set_input` writes, and a
                    // second GPS part costs no second downcast here.
                    if let Some(gps) = stream.as_any().and_then(|a| {
                        a.downcast_ref::<
                            labwired_core::peripherals::components::declarative_uart::DeclarativeUartDevice,
                        >()
                    }) {
                        states.push(serde_json::json!({
                            "id": binding.id,
                            "kind": "neo6m-gps",
                            "lat": gps.slot("lat").unwrap_or(0.0),
                            "lon": gps.slot("lon").unwrap_or(0.0),
                            "has_fix": gps.slot("fix").unwrap_or(0.0) >= 0.5,
                        }));
                        break;
                    }
                }
            }
        }

        serde_wasm_bindgen::to_value(&states).unwrap_or(JsValue::NULL)
    }

    /// List all peripherals: [{ name, base_address }]
    #[wasm_bindgen]
    pub fn get_peripheral_list(&self) -> JsValue {
        // A panic here would throw a JS exception straight out of this wasm
        // frame; JS exceptions do NOT run Rust destructors, so the
        // wasm-bindgen borrow guard would never drop and EVERY later call
        // would fail with "recursive use of an object". Never panic in an
        // accessor — answer neutrally instead.
        let Some(machine) = self.machine.as_ref() else {
            return JsValue::NULL;
        };
        let list: Vec<serde_json::Value> = machine
            .bus
            .peripherals
            .iter()
            .map(|p| {
                serde_json::json!({
                    "name": p.name,
                    "base_address": format!("0x{:08X}", p.base),
                })
            })
            .collect();
        serde_wasm_bindgen::to_value(&list).unwrap_or(JsValue::NULL)
    }

    /// Universal inspect: decoded register + artifact state for one peripheral
    /// (`name = Some`) or all (`name = None`). Serializes a
    /// [`labwired_core::inspect::MachineInspect`]. In summary mode
    /// (`include_bytes = false`) large artifact payloads (framebuffers) are
    /// omitted; each artifact still carries `meta.generation` so the UI can skip
    /// re-pulling unchanged buffers. Snapshot semantics — reads the current
    /// paused machine state, side-effect-free.
    ///
    /// Two fields of that payload changed shape and the UI must handle both:
    /// `devices` (new) lists the external I²C/SPI devices the manifest placed,
    /// which are owned by their controller and so never appeared under
    /// `peripherals`; and `peripherals[].registers[].value` is now `null`
    /// rather than `0` when the model did not answer the probe, so an
    /// unmodeled-but-named register must render as unknown, not as zero.
    #[wasm_bindgen]
    pub fn inspect(&self, name: Option<String>, include_bytes: bool) -> JsValue {
        // A panic here would throw a JS exception straight out of this wasm
        // frame; JS exceptions do NOT run Rust destructors, so the
        // wasm-bindgen borrow guard would never drop and EVERY later call
        // would fail with "recursive use of an object". Never panic in an
        // accessor — answer neutrally instead.
        let Some(machine) = self.machine.as_ref() else {
            return JsValue::NULL;
        };
        let opts = labwired_core::inspect::InspectOpts {
            include_bytes,
            peripheral: None,
        };
        let mi = machine.inspect(name.as_deref(), &opts);
        // Round-trip through `serde_json` so `js_safe_meta` can reach the
        // artifact `generation` values. Without it this returned `null` — not
        // for a filtered peripheral, but for the WHOLE payload, on every
        // machine that has a panel: a 64-bit FNV hash is past 2^53 and
        // `serde_wasm_bindgen` refuses the entire document rather than the
        // field. Every inspect surface in the browser has been blind to
        // exactly the machines it exists to describe.
        let Ok(value) = serde_json::to_value(&mi) else {
            return JsValue::NULL;
        };
        serde_wasm_bindgen::to_value(&js_safe_meta(&value)).unwrap_or(JsValue::NULL)
    }

    /// Raw escape hatch: read `len` bytes at absolute `addr`, side-effect-free.
    /// Bytes outside any mapped region read back as `0` here (the honest
    /// mapped/unmapped markers live on the core [`labwired_core::Machine::peek`]
    /// / the `inspect` payload; this raw byte view is the fast path).
    ///
    /// Errors when there is no machine at all, rather than handing back an empty
    /// buffer: a zero-length read is data-shaped, so a caller that checks
    /// `.length` could not tell "nothing is mapped here" from "this simulator
    /// never started". The per-byte lossy zero-fill above is unchanged.
    #[wasm_bindgen]
    pub fn peek(&self, addr: u32, len: u32) -> Result<Box<[u8]>, JsValue> {
        let machine = self.machine_or_err()?;
        Ok(machine
            .peek(addr as u64, len as usize)
            .to_lossy_bytes()
            .into_boxed_slice())
    }

    /// Read the IO-Link master peer's live state. The optional evaluation phase
    /// and error are read-only diagnostics, null for legacy peers.
    /// Returns `null` if no master is wired.
    #[wasm_bindgen]
    pub fn get_iolink_master_state(&self) -> JsValue {
        use labwired_core::peripherals::components::{IolinkLinkState, IolinkMaster};
        // A panic here would throw a JS exception straight out of this wasm
        // frame; JS exceptions do NOT run Rust destructors, so the
        // wasm-bindgen borrow guard would never drop and EVERY later call
        // would fail with "recursive use of an object". Never panic in an
        // accessor — answer neutrally instead.
        let Some(machine) = self.machine.as_ref() else {
            return JsValue::NULL;
        };
        for p in &machine.bus.peripherals {
            let Some(any) = p.dev.as_any() else {
                continue;
            };
            let Some(uart) = any.downcast_ref::<labwired_core::peripherals::uart::Uart>() else {
                continue;
            };
            for stream in &uart.attached_streams {
                if let Some(m) = stream
                    .as_any()
                    .and_then(|a| a.downcast_ref::<IolinkMaster>())
                {
                    let link = match m.link_state {
                        IolinkLinkState::Startup => "startup",
                        IolinkLinkState::Operate => "operate",
                    };
                    let v = serde_json::json!({
                        "link_state": link,
                        "pd_valid": m.pd_valid,
                        "input_byte": m.input_byte(),
                        "evaluation_phase": m.evaluation_phase(),
                        "evaluation_error": m.evaluation_error(),
                    });
                    return serde_wasm_bindgen::to_value(&v).unwrap_or(JsValue::NULL);
                }
            }
        }
        JsValue::NULL
    }
}

#[cfg(test)]
mod motor_state_tests {
    use super::*;
    use labwired_core::bus::MotorSnapshot;

    #[test]
    fn motor_states_use_stable_browser_kinds_and_current_shapes() {
        let states = motor_states_json(vec![
            MotorSnapshot {
                id: "wheel".into(),
                kind: "dc",
                position_rad: 1.25,
                speed_rpm: 42.0,
                speed_rpm_peak_abs: 42.0,
                speed_rpm_max: 42.0,
                speed_rpm_min: 0.0,
                torque_nm: 0.3,
                current_a: Some(2.5),
                phase_currents_a: None,
                bus_voltage_v: Some(12.0),
                commutation_sector: None,
                control_state: "forward".into(),
                quadratic_drag_nm_per_rad_s2: Some(9e-7),
                coupling: None,
                faults: vec!["stalled".into()],
            },
            MotorSnapshot {
                id: "spindle".into(),
                kind: "bldc",
                position_rad: 2.5,
                speed_rpm: 84.0,
                speed_rpm_peak_abs: 84.0,
                speed_rpm_max: 84.0,
                speed_rpm_min: 0.0,
                torque_nm: 0.6,
                current_a: Some(3.0),
                phase_currents_a: Some([1.0, -0.25, -0.75]),
                bus_voltage_v: Some(24.0),
                commutation_sector: Some(4),
                control_state: "sector:4".into(),
                quadratic_drag_nm_per_rad_s2: Some(9e-7),
                coupling: None,
                faults: vec!["open-phase-a".into()],
            },
        ]);

        assert_eq!(states[0]["kind"], "dc-motor");
        assert_eq!(states[0]["current_a"], 2.5);
        assert!(states[0].get("phase_currents_a").is_none());
        assert!(states[0].get("commutation_sector").is_none());
        assert_eq!(states[1]["kind"], "bldc-motor");
        assert_eq!(states[1]["current_a"], 3.0);
        assert_eq!(
            states[1]["phase_currents_a"],
            serde_json::json!([1.0, -0.25, -0.75])
        );
        assert_eq!(states[1]["commutation_sector"], 4);
        assert_eq!(states[0]["quadratic_drag_nm_per_rad_s2"], 9e-7);
        assert_eq!(states[1]["quadratic_drag_nm_per_rad_s2"], 9e-7);
        assert_eq!(states[1]["faults"], serde_json::json!(["open-phase-a"]));
    }
    #[test]
    fn unobserved_bldc_fields_remain_explicit_null() {
        for (control_state, sector) in
            [("circuit:no-current", Some(0)), ("fault:integration", None)]
        {
            let states = motor_states_json(vec![MotorSnapshot {
                id: "M1".into(),
                kind: "bldc",
                position_rad: 0.0,
                speed_rpm: 0.0,
                speed_rpm_peak_abs: 0.0,
                speed_rpm_max: 0.0,
                speed_rpm_min: 0.0,
                torque_nm: 0.0,
                current_a: None,
                phase_currents_a: None,
                bus_voltage_v: None,
                commutation_sector: sector,
                control_state: control_state.into(),
                quadratic_drag_nm_per_rad_s2: Some(0.0),
                coupling: Some(labwired_core::bus::MotorCoupling {
                    mode: "interval-start-zero-order-hold",
                    step_ns: None,
                    completed_time_ns: None,
                }),
                faults: Vec::new(),
            }]);
            assert_eq!(
                states[0].get("phase_currents_a"),
                Some(&serde_json::Value::Null)
            );
            assert_eq!(states[0].get("current_a"), Some(&serde_json::Value::Null));
            assert_eq!(
                states[0].get("bus_voltage_v"),
                Some(&serde_json::Value::Null)
            );
            assert_eq!(
                states[0].get("commutation_sector"),
                Some(&serde_json::json!(sector))
            );
            assert_eq!(states[0]["control_state"], control_state);
        }
    }

    #[test]
    fn circuit_motor_readback_preserves_unknown_measurements_and_boundary_timing() {
        let states = motor_states_json(vec![labwired_core::bus::MotorSnapshot {
            id: "M1".into(),
            kind: "bldc",
            position_rad: 0.1,
            speed_rpm: 2.0,
            speed_rpm_peak_abs: 2.0,
            speed_rpm_max: 2.0,
            speed_rpm_min: 0.0,
            torque_nm: 0.03,
            current_a: None,
            phase_currents_a: Some([0.0, -1.0, 1.0]),
            bus_voltage_v: None,
            commutation_sector: Some(0),
            control_state: "circuit".into(),
            quadratic_drag_nm_per_rad_s2: Some(9e-7),
            coupling: Some(labwired_core::bus::MotorCoupling {
                mode: "interval-start-zero-order-hold",
                step_ns: Some(100),
                completed_time_ns: Some(300),
            }),
            faults: Vec::new(),
        }]);
        assert!(states[0]["current_a"].is_null());
        assert!(states[0]["bus_voltage_v"].is_null());
        assert_eq!(
            states[0]["phase_currents_a"],
            serde_json::json!([0.0, -1.0, 1.0])
        );
        assert_eq!(states[0]["coupling"]["step_ns"], 100);
        assert_eq!(states[0]["coupling"]["completed_time_ns"], 300);
    }
}

/// The regression that made this module's shared [`LogicRef`] necessary.
///
/// The analyzer sends ONE array holding every armed channel. Before this,
/// `sample_logic_signals` declared its own copy of the ref struct with `pin`
/// REQUIRED, so the moment a user switched one lane to a wire probe the array
/// failed to deserialize, `sample_logic_signals` returned `null`, and the live
/// level column went blank on every pad lane too. Nothing threw; the readout
/// just stopped. These deserialize the real type, not a mirror of it.
#[cfg(test)]
mod logic_ref_deserialize_tests {
    use super::LogicRef;

    #[test]
    fn a_wire_ref_beside_a_pad_ref_does_not_null_the_whole_array() {
        let refs: Vec<LogicRef> = serde_json::from_str(
            r#"[{"kind":"gpio","peripheral":"gpioa","pin":5},
                {"kind":"wire","peripheral":"usart2","line":"TX"}]"#,
        )
        .expect("a mixed pad/wire watch set must deserialize as one array");

        assert_eq!(refs.len(), 2);
        assert_eq!(refs[0].pin, 5);
        assert_eq!(refs[0].line, None);
        assert_eq!(refs[1].line.as_deref(), Some("TX"));
        // A wire ref has no pad. `0` here is serde's default filling an absent
        // field, never a claim that the wire sits on pin 0 — the `kind` is what
        // the read path branches on.
        assert_eq!(refs[1].pin, 0);
    }

    #[test]
    fn a_pad_ref_needs_no_line_field() {
        let refs: Vec<LogicRef> =
            serde_json::from_str(r#"[{"kind":"gpio","peripheral":"gpiob","pin":3}]"#)
                .expect("the pad shape that predates wire channels must still parse");
        assert_eq!(refs[0].kind, "gpio");
        assert_eq!(refs[0].peripheral, "gpiob");
        assert_eq!(refs[0].line, None);
    }
}

#[cfg(test)]
mod js_safe_meta_tests {
    use super::js_safe_meta;
    use serde_json::json;

    #[test]
    fn js_safe_meta_preserves_safe_numbers_and_exact_wide_unsigned_values() {
        let boundary = 1_u64 << 53;
        assert_eq!(js_safe_meta(&json!(0)), json!(0));
        assert_eq!(js_safe_meta(&json!(boundary - 1)), json!(boundary - 1));
        assert_eq!(js_safe_meta(&json!(boundary)), json!("9007199254740992"));
        assert_eq!(
            js_safe_meta(&json!(boundary + 1)),
            json!("9007199254740993")
        );
        assert_eq!(
            js_safe_meta(&json!(u64::MAX)),
            json!("18446744073709551615")
        );
    }

    #[test]
    fn js_safe_meta_normalizes_nested_copies_without_changing_native_metadata() {
        let native = json!({
            "registers": [u32::MAX, 0],
            "nested": [{"rsf_due": u64::MAX, "anchor_cycle": 0}],
            "label": "rtc",
            "running": false,
            "missing": null,
            "negative": -7,
            "voltage": 3.3,
        });
        let normalized = js_safe_meta(&native);
        let mut expected = native.clone();
        expected["nested"][0]["rsf_due"] = json!("18446744073709551615");
        assert_eq!(normalized, expected);
        assert_eq!(native["nested"][0]["rsf_due"].as_u64(), Some(u64::MAX));
    }
}
