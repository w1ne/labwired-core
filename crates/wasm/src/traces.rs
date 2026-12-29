// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

//! WasmSimulator trace-snapshot accessors (UART / WiFi-air / FDCAN / IO-Link),
//! exported via a second #[wasm_bindgen] impl block. Split out of lib.rs.

use crate::lab_tools;
use crate::*;
use wasm_bindgen::prelude::*;

#[wasm_bindgen]
impl WasmSimulator {
    /// Recent-first nRF radio trace from this simulator's actual lab air.
    /// A legacy standalone radio keeps its existing default-air behaviour.
    #[wasm_bindgen]
    pub fn air_trace_snapshot(&self) -> JsValue {
        let trace = self
            .machine
            .as_ref()
            .and_then(|machine| machine.bus.nrf_air())
            .map(|air| air.trace_snapshot())
            .unwrap_or_default();
        serde_wasm_bindgen::to_value(&trace).unwrap_or(JsValue::NULL)
    }

    /// Drain UART TX output bytes accumulated since the last call.
    #[wasm_bindgen]
    pub fn drain_uart_output(&self) -> Vec<u8> {
        if let Ok(mut buf) = self.uart_sink.lock() {
            let data = buf.clone();
            buf.clear();
            data
        } else {
            Vec::new()
        }
    }

    /// Drain SEGGER RTT output bytes accumulated since the last call. Empty for
    /// firmware that does not link the vendor RTT library (nothing is attached).
    ///
    /// Errors when this simulator has no machine. An empty buffer is "the
    /// machine produced no RTT bytes", which a missing machine is not.
    #[wasm_bindgen]
    pub fn drain_rtt_output(&self) -> Result<Vec<u8>, JsValue> {
        Ok(self.machine_or_err()?.bus.drain_rtt_output())
    }

    /// Whether the SEGGER RTT probe model is attached to this machine —
    /// i.e. the firmware ELF resolved a `_SEGGER_RTT` symbol. The console
    /// shows its RTT source only when this is true, so a lab without RTT
    /// never grows a dead toggle.
    ///
    /// Errors when this simulator has no machine. `Ok(false)` means a loaded
    /// machine has no RTT model, which a missing machine is not.
    #[wasm_bindgen]
    pub fn rtt_attached(&self) -> Result<bool, JsValue> {
        Ok(self.machine_or_err()?.bus.segger_rtt_status().is_some())
    }

    /// Drain ARM semihosting output captured since the last call. Empty when
    /// firmware has not executed `bkpt #0xAB`. Not mixed into UART, RTT, or ITM.
    #[wasm_bindgen]
    pub fn drain_semihosting_output(&self) -> Result<Vec<u8>, JsValue> {
        Ok(self.machine_or_err()?.bus.drain_semihosting_output())
    }

    /// True once any `bkpt #0xAB` has retired on this machine, so a UART-only
    /// Cortex-M lab does not grow a dead source button.
    #[wasm_bindgen]
    pub fn semihosting_attached(&self) -> Result<bool, JsValue> {
        Ok(self.machine_or_err()?.bus.semihosting_attached())
    }

    /// Append host bytes for `SYS_READ` (stdin, handle 0). Does not block the guest.
    #[wasm_bindgen]
    pub fn write_semihosting_input(&self, data: &[u8]) -> Result<(), JsValue> {
        self.record(lab_tools::Op::WriteSemihosting(data.to_vec()));
        self.machine_or_err()?.bus.write_semihosting_input(data);
        Ok(())
    }

    /// Push bytes into RTT down-channel 0, the buffer `SEGGER_RTT_GetKey` and
    /// `SEGGER_RTT_Read` drain. No-op success when the machine has no RTT model
    /// is the wrong signal — callers learn that from `rtt_attached`.
    #[wasm_bindgen]
    pub fn feed_rtt_input(&self, data: &[u8]) -> Result<(), JsValue> {
        self.record(lab_tools::Op::FeedRtt(data.to_vec()));
        let machine = self.machine_or_err()?;
        if !machine.bus.write_rtt_input(data) {
            return Err(JsValue::from_str("SEGGER RTT is not attached"));
        }
        Ok(())
    }

    /// Drain ITM stimulus port 0 bytes accumulated since the last call.
    /// Empty when the machine has no ITM or firmware has not emitted.
    ///
    /// Errors when this simulator has no machine. An empty buffer is "the
    /// machine produced no ITM bytes", which a missing machine is not.
    #[wasm_bindgen]
    pub fn drain_itm_output(&self) -> Result<Vec<u8>, JsValue> {
        Ok(self.machine_or_err()?.bus.drain_itm_output())
    }

    /// True once firmware has written ITM_TCR, ITM_TER, or any stimulus port.
    /// There is no ELF symbol. A Cortex-M image that never touches ITM stays
    /// false, and a non-Cortex-M machine stays false.
    ///
    /// Errors when this simulator has no machine.
    #[wasm_bindgen]
    pub fn itm_attached(&self) -> Result<bool, JsValue> {
        Ok(self.machine_or_err()?.bus.itm_attached())
    }

    /// Why the Serial pane can be empty while the firmware is talking.
    ///
    /// An ESP32-C3/S3 has two consoles and a board's USB socket is soldered to
    /// exactly one of them, so the twin taps one — the same one the developer's
    /// cable is on. If the firmware prints to the OTHER one, a real board shows
    /// nothing and the twin faithfully shows nothing too. That is correct, and
    /// completely baffling, so this says what happened.
    ///
    /// `null` when nothing was lost. See `labwired_core::console`.
    #[wasm_bindgen]
    pub fn console_mismatch(&self) -> Option<String> {
        self.console.mismatch()
    }

    /// Raw bytes the firmware wrote to the console this board's USB connector is
    /// not wired to. Empty when there are none. Diagnostic only — these bytes
    /// are deliberately NOT merged into the Serial pane, because no real board
    /// would have delivered them.
    #[wasm_bindgen]
    pub fn unheard_console_output(&self) -> Vec<u8> {
        self.console.unheard_output()
    }

    /// Non-consuming UART trace snapshot for instruments such as the logic analyzer.
    ///
    /// Reads the machine's ONE bus trace and groups by bus name. It does NOT
    /// walk peripherals looking for a concrete type, and that is the whole
    /// point: this used to be `downcast_ref::<Uart>()`, which silently found
    /// only the generic STM32-family model. `EspUart` (ESP32-C3 / ESP32-S3),
    /// `Esp32Uart`, `Nrf52Uarte` and `Nrf54lUarte` are all UARTs and none of
    /// them is a `Uart`, so on every ESP and nRF lab this returned `[]` — the
    /// analyzer's UART panel sat empty forever with nothing to indicate an
    /// error. Asking the trace what it recorded, rather than asking the type
    /// system what a UART is, is what makes the answer complete.
    #[wasm_bindgen]
    pub fn uart_trace_snapshot(&self) -> JsValue {
        use labwired_core::bus::bus_trace::{BusDir, BusPayload};

        let Some(machine) = self.machine.as_ref() else {
            return serde_wasm_bindgen::to_value(&Vec::<serde_json::Value>::new())
                .unwrap_or(JsValue::NULL);
        };

        // Bus name → its UART events, in first-seen order so the panel's
        // instrument list is stable across polls.
        let mut order: Vec<String> = Vec::new();
        let mut by_bus: std::collections::HashMap<String, Vec<serde_json::Value>> =
            std::collections::HashMap::new();
        for e in machine.bus.bus_trace_snapshot() {
            let BusPayload::Uart { direction, byte } = e.payload else {
                continue;
            };
            let events = by_bus.entry(e.bus.clone()).or_insert_with(|| {
                order.push(e.bus.clone());
                Vec::new()
            });
            events.push(serde_json::json!({
                "seq": e.seq,
                "cycle": e.cycle,
                "direction": match direction { BusDir::Tx => "tx", BusDir::Rx => "rx" },
                "byte": byte,
            }));
        }

        let snapshots = order
            .into_iter()
            .map(|bus| {
                let events = by_bus.remove(&bus).unwrap_or_default();
                serde_json::json!({ "peripheral": bus, "events": events })
            })
            .collect::<Vec<_>>();

        serde_wasm_bindgen::to_value(&snapshots).unwrap_or(JsValue::NULL)
    }

    /// Non-consuming WiFi 802.11 frame-trace snapshot for the network analyzer
    /// (the WiFi analog of `air_trace_snapshot`). Returns, per ESP32-C3 WiFi MAC,
    /// the recently captured TX/RX frames (most-recent first); the analyzer UI
    /// decodes 802.11 type/addresses and the L3 payload (DHCP/ARP/IP).
    #[wasm_bindgen]
    pub fn wifi_trace_snapshot(&self) -> JsValue {
        let Some(machine) = self.machine.as_ref() else {
            return serde_wasm_bindgen::to_value(&Vec::<serde_json::Value>::new())
                .unwrap_or(JsValue::NULL);
        };

        let snapshots = machine
            .bus
            .peripherals
            .iter()
            .filter_map(|p| {
                let any = p.dev.as_any()?;
                let mac = any
                    .downcast_ref::<labwired_core::peripherals::esp32c3::wifi_mac::Esp32c3WifiMac>(
                    )?;
                Some(serde_json::json!({
                    "peripheral": p.name,
                    "frames": mac.trace_snapshot(),
                }))
            })
            .collect::<Vec<_>>();

        serde_wasm_bindgen::to_value(&snapshots).unwrap_or(JsValue::NULL)
    }

    /// Non-consuming FDCAN frame trace snapshot for CAN/UDS instruments.
    #[wasm_bindgen]
    pub fn fdcan_trace_snapshot(&self) -> JsValue {
        let Some(machine) = self.machine.as_ref() else {
            return serde_wasm_bindgen::to_value(&Vec::<serde_json::Value>::new())
                .unwrap_or(JsValue::NULL);
        };

        // One ring, one read. FDCAN (H5) and bxCAN (F1/F4) both record into it,
        // so a third CAN controller family joins by recording — not by adding a
        // downcast arm here that someone has to remember to write.
        let snapshots =
            labwired_core::peripherals::can_trace_snapshot_all(&machine.bus.bus_trace_snapshot());

        serde_wasm_bindgen::to_value(&snapshots).unwrap_or(JsValue::NULL)
    }

    /// Non-consuming universal bus trace snapshot for logic analyzers.
    /// Returns the shared bus event log (seq, bus, payload) grouped by bus type.
    #[wasm_bindgen]
    pub fn bus_trace_snapshot(&self) -> JsValue {
        let Some(machine) = self.machine.as_ref() else {
            return serde_wasm_bindgen::to_value(&Vec::<serde_json::Value>::new())
                .unwrap_or(JsValue::NULL);
        };
        serde_wasm_bindgen::to_value(&machine.bus.bus_trace_snapshot()).unwrap_or(JsValue::NULL)
    }

    /// Snapshot of the IO-Link master's captured transactions (oldest→newest),
    /// for the IO-Link Analyzer instrument. Empty array if no master is wired.
    #[wasm_bindgen]
    pub fn iolink_trace_snapshot(&self) -> JsValue {
        use labwired_core::peripherals::components::IolinkMaster;
        let Some(machine) = self.machine.as_ref() else {
            return serde_wasm_bindgen::to_value(&Vec::<
                labwired_core::peripherals::components::IolinkXfer,
            >::new())
            .unwrap_or(JsValue::NULL);
        };
        for p in &machine.bus.peripherals {
            let Some(any) = p.dev.as_any() else { continue };
            let Some(uart) = any.downcast_ref::<labwired_core::peripherals::uart::Uart>() else {
                continue;
            };
            for stream in &uart.attached_streams {
                if let Some(m) = stream
                    .as_any()
                    .and_then(|a| a.downcast_ref::<IolinkMaster>())
                {
                    let trace = m.trace_snapshot();
                    return serde_wasm_bindgen::to_value(&trace).unwrap_or(JsValue::NULL);
                }
            }
        }
        serde_wasm_bindgen::to_value(
            &Vec::<labwired_core::peripherals::components::IolinkXfer>::new(),
        )
        .unwrap_or(JsValue::NULL)
    }

    /// Clear the IO-Link master's trace ring.
    #[wasm_bindgen]
    pub fn iolink_trace_clear(&mut self) {
        use labwired_core::peripherals::components::IolinkMaster;
        let Some(machine) = self.machine.as_mut() else {
            return;
        };
        for p in &mut machine.bus.peripherals {
            let Some(any) = p.dev.as_any_mut() else {
                continue;
            };
            let Some(uart) = any.downcast_mut::<labwired_core::peripherals::uart::Uart>() else {
                continue;
            };
            for stream in &mut uart.attached_streams {
                if let Some(m) = stream
                    .as_any_mut()
                    .and_then(|a| a.downcast_mut::<IolinkMaster>())
                {
                    m.trace_clear();
                    return;
                }
            }
        }
    }

    /// Channel table of the in-core analog engine's waveform trace: one entry
    /// per probed model output plus any extra `trace:` expressions, each with
    /// its unit (`"V"` or `"A"`).
    ///
    /// Empty until a co-simulation runner carrying an `adapter: analog` model
    /// is attached to the machine. Empty is the honest answer for a lab with no
    /// circuit in it: the oscilloscope shows no channels rather than a flat
    /// line at zero that nothing measured.
    #[wasm_bindgen]
    pub fn analog_channels(&self) -> Result<JsValue, JsValue> {
        let channels = self
            .machine
            .as_ref()
            .map(|machine| machine.analog_channels())
            .unwrap_or_default();
        serde_wasm_bindgen::to_value(&channels)
            .map_err(|err| JsValue::from_str(&format!("analog_channels: {err}")))
    }

    /// Analog samples newer than `cursor`, plus the cursor to pass next time.
    ///
    /// Cursors are sample sequence numbers, the same contract as
    /// `read_logic_edges`, and are JS numbers for the same reason: sample
    /// counts stay far under 2^53, and a `BigInt` at this boundary would make
    /// the scope panel the only caller in the playground that cannot pass a
    /// plain `0`.
    ///
    /// `dropped` counts samples the ring overwrote before they were read, so
    /// the panel can mark a gap instead of drawing a straight line across one.
    #[wasm_bindgen]
    pub fn analog_trace_snapshot(&self, cursor: f64) -> Result<JsValue, JsValue> {
        let cursor = if cursor.is_finite() && cursor >= 0.0 {
            cursor as u64
        } else {
            return Err(JsValue::from_str(
                "analog_trace_snapshot: cursor must be a non-negative number",
            ));
        };
        serde_wasm_bindgen::to_value(&self.analog_trace_batch(cursor))
            .map_err(|err| JsValue::from_str(&format!("analog_trace_snapshot: {err}")))
    }

    /// The run-long, change-point series of every analog channel (a coil's
    /// `i(L1)`, a probed node): the same block `labwired test` writes as
    /// `result.json`'s `analog_series`, so a hosted oracle reads the identical
    /// evidence. `null` when no co-simulation session is attached.
    #[wasm_bindgen]
    pub fn analog_series(&self) -> Result<JsValue, JsValue> {
        let series = self
            .machine
            .as_ref()
            .and_then(|machine| machine.analog_series());
        serde_wasm_bindgen::to_value(&series)
            .map_err(|err| JsValue::from_str(&format!("analog_series: {err}")))
    }

    /// Bounded live numeric observations on their own per-machine epoch and
    /// cursor. Plain JS numbers, not BigInt. max_points trims only this read;
    /// historical analog_series and the co-simulation cursor are unchanged.
    #[wasm_bindgen]
    pub fn live_numeric_capture(&self, cursor: f64, max_points: f64) -> Result<JsValue, JsValue> {
        const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;
        if !cursor.is_finite() || cursor < 0.0 || cursor.fract() != 0.0 || cursor > MAX_SAFE_INTEGER
        {
            return Err(JsValue::from_str(
                "live_numeric_capture: cursor must be an exact non-negative safe integer",
            ));
        }
        if !max_points.is_finite()
            || max_points < 1.0
            || max_points.fract() != 0.0
            || max_points > MAX_SAFE_INTEGER
        {
            return Err(JsValue::from_str(
                "live_numeric_capture: maxPoints must be an exact positive safe integer",
            ));
        }
        // The ring cannot return more than its fixed native capacity. Clamp
        // before conversion so wasm32 usize cannot saturate a large JS limit.
        let max_points = max_points
            .min(labwired_core::live_numeric::DEFAULT_LIVE_NUMERIC_POINTS as f64)
            as usize;
        let batch = self
            .machine
            .as_ref()
            .and_then(|machine| machine.live_numeric_capture(cursor as u64, max_points));
        // Null is part of the additive API contract for absent producers and
        // unknown horizons. Do not let the serializer turn Option::None into
        // an omitted/undefined field that a transport cannot distinguish.
        serde::Serialize::serialize(
            &batch,
            &serde_wasm_bindgen::Serializer::new().serialize_missing_as_null(true),
        )
        .map_err(|err| JsValue::from_str(&format!("live_numeric_capture: {err}")))
    }

    /// UDS evidence for this run: each `uds-tester`'s executed steps (request,
    /// expected, response, cycles, pass/fail), the CAN frames on the tester
    /// ids decoded as ISO-TP and UDS, and the firmware console lines. `null`
    /// when the lab has no `uds-tester` (a real answer, not a failure); throws
    /// when no machine is loaded.
    #[wasm_bindgen]
    pub fn uds_evidence(&self) -> Result<JsValue, JsValue> {
        let machine = self
            .machine
            .as_ref()
            .ok_or_else(|| JsValue::from_str("uds_evidence: no machine is loaded"))?;
        serde_wasm_bindgen::to_value(&machine.bus.uds_evidence())
            .map_err(|err| JsValue::from_str(&format!("uds_evidence: {err}")))
    }

    /// The UDS evidence report (Markdown) for this run: the same renderer the
    /// CLI uses for `uds-report.md`. `meta_json` carries what only the page
    /// knows, all optional: `{"title", "firmware", "firmware_sha256",
    /// "system", "chip", "tool_versions": [[tool, version]], "reproduce":
    /// [line], "extra_limits": [line]}`. The verdict is PASS only when every
    /// tester finished its script; each tester's result is one assertion.
    #[wasm_bindgen]
    pub fn uds_report_markdown(&self, meta_json: &str) -> Result<String, JsValue> {
        let machine = self
            .machine
            .as_ref()
            .ok_or_else(|| JsValue::from_str("uds_report_markdown: no machine is loaded"))?;
        uds_report_for_bus(&machine.bus, meta_json).map_err(|e| JsValue::from_str(&e))
    }
}

/// [`WasmSimulator::uds_report_markdown`] without the JS boundary, so native
/// tests can drive it.
pub(crate) fn uds_report_for_bus(
    bus: &labwired_core::bus::SystemBus,
    meta_json: &str,
) -> Result<String, String> {
    use labwired_core::uds_evidence::{render_markdown, ReportAssertion, ReportMeta};
    let ev = bus
        .uds_evidence()
        .ok_or_else(|| "uds_report_markdown: this lab has no uds-tester".to_string())?;
    let meta: serde_json::Value = if meta_json.trim().is_empty() {
        serde_json::Value::Null
    } else {
        serde_json::from_str(meta_json)
            .map_err(|e| format!("uds_report_markdown: meta is not JSON: {e}"))?
    };
    let text = |k: &str| meta.get(k).and_then(|v| v.as_str()).map(str::to_string);
    let lines = |k: &str| -> Vec<String> {
        meta.get(k)
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default()
    };
    let mut tool_versions: Vec<(String, String)> = vec![(
        "labwired-core (wasm)".to_string(),
        env!("CARGO_PKG_VERSION").to_string(),
    )];
    if let Some(pairs) = meta.get("tool_versions").and_then(|v| v.as_array()) {
        for p in pairs {
            if let (Some(k), Some(v)) = (
                p.get(0).and_then(|v| v.as_str()),
                p.get(1).and_then(|v| v.as_str()),
            ) {
                tool_versions.push((k.to_string(), v.to_string()));
            }
        }
    }
    let assertions: Vec<ReportAssertion> = ev
        .testers
        .iter()
        .map(|t| ReportAssertion {
            text: format!("uds_tester: {} result=Done", t.id),
            passed: t.result == "done",
        })
        .collect();
    let meta = ReportMeta {
        title: text("title").unwrap_or_else(|| "browser run".to_string()),
        passed: assertions.iter().all(|a| a.passed),
        firmware_path: text("firmware"),
        firmware_sha256: text("firmware_sha256"),
        system_path: text("system"),
        chip: text("chip"),
        tool_versions,
        assertions,
        reproduce: lines("reproduce"),
        extra_limits: lines("extra_limits"),
    };
    Ok(render_markdown(&meta, &ev))
}

impl WasmSimulator {
    /// The live analog ring behind [`Self::analog_trace_snapshot`]: the samples
    /// newer than `cursor` that the co-simulation session's analog models wrote,
    /// and an empty batch when no session is attached.
    pub(crate) fn analog_trace_batch(
        &self,
        cursor: u64,
    ) -> labwired_core::analog::AnalogTraceBatch {
        self.machine
            .as_ref()
            .map(|machine| machine.analog_trace_snapshot(cursor))
            .unwrap_or_default()
    }
}

/// Parse once per database, then decode payloads from the CAN trace as they arrive.
#[wasm_bindgen]
pub struct CanDbcDecoder {
    dbc: labwired_core::network::dbc::Dbc,
}

#[wasm_bindgen]
impl CanDbcDecoder {
    #[wasm_bindgen(constructor)]
    pub fn new(source: &str) -> Result<CanDbcDecoder, JsValue> {
        let dbc = labwired_core::network::dbc::Dbc::parse(source).map_err(JsValue::from)?;
        Ok(Self { dbc })
    }

    /// Data frames only. The caller retains the original timestamps and raw bytes.
    pub fn decode(&self, id: u32, extended: bool, data: &[u8]) -> Result<JsValue, JsValue> {
        let value = self.dbc.decode(id, extended, data).map_err(JsValue::from)?;
        serde::Serialize::serialize(&value, &serde_wasm_bindgen::Serializer::json_compatible())
            .map_err(|e| JsValue::from_str(&e.to_string()))
    }
}

#[cfg(test)]
mod uds_evidence_through_the_playground_path {
    //! The browser's UDS report, driven through the entry points the
    //! playground bridge uses (`new_from_config_arm`, then `step_batch`), on
    //! the committed H563 UDS ECU firmware the `stm32h5-uds-ecu` lab ships.
    use crate::{ChipDescriptor, SystemManifest, WasmSimulator};

    fn run(max_batches: usize) -> WasmSimulator {
        let chip: ChipDescriptor =
            serde_yaml::from_str(include_str!("../../../configs/chips/stm32h563.yaml")).unwrap();
        let manifest: SystemManifest =
            serde_yaml::from_str(include_str!("../../../examples/h563-uds-ecu/system.yaml"))
                .unwrap();
        let firmware = include_bytes!("../../../examples/h563-uds-ecu/firmware/h563_uds_ecu.elf");
        let mut sim =
            WasmSimulator::new_from_config_arm(&chip, &manifest, firmware, &Default::default())
                .expect("simulator builds");
        for _ in 0..max_batches {
            sim.step_batch(100_000).expect("batch advances");
            let done = sim.machine.as_ref().is_some_and(|m| {
                m.bus.can_uds_testers.iter().all(|t| {
                    t.state == labwired_core::bus::CanUdsTesterState::Done
                        || t.state == labwired_core::bus::CanUdsTesterState::Failed
                })
            });
            if done {
                break;
            }
        }
        sim
    }

    #[test]
    fn browser_report_matches_the_cli_scenario() {
        let sim = run(200);
        let bus = &sim.machine.as_ref().unwrap().bus;
        let md = super::uds_report_for_bus(
            bus,
            r#"{"title":"stm32h5-uds-ecu","firmware_sha256":"abc","tool_versions":[["playground","test"]]}"#,
        )
        .expect("report renders");
        assert!(md.contains("**Verdict: PASS**"), "{md}");
        assert!(md.contains("| playground | test |"));
        assert!(md.contains("FF len=603"));
        assert!(md.contains("FC CTS BS=0 STmin=0"));
        assert!(md.contains("NegativeResponse WriteDataByIdentifier NRC 0x31"));
        assert!(md.contains("ECUReset positive response"));
        let ev = bus.uds_evidence().unwrap();
        assert_eq!(ev.testers[0].steps_passed, ev.testers[0].steps_total);
    }

    #[test]
    fn browser_report_is_fail_before_the_script_finishes() {
        let sim = run(0);
        let md = super::uds_report_for_bus(&sim.machine.as_ref().unwrap().bus, "")
            .expect("report renders");
        assert!(md.contains("**Verdict: FAIL**"), "{md}");
    }
}
