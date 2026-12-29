// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

//! CAN diagnostic / UDS / log-player helpers attached to the bus.
//! MCU-agnostic host-side test devices (not SoC peripheral models), plus the
//! per-tick `SystemBus` service methods that drive them.

pub struct CanDiagnosticTester {
    pub id: String,
    pub connection: String,
    pub request_id: u32,
    pub request_data: Vec<u8>,
    pub sent: bool,
}

/// Stateful ISO-TP / UDS tester driving a *multi-frame* SecurityAccess exchange
/// against an emulated ECU's CAN controller running in **normal** mode (not
/// loopback). Unlike [`CanDiagnosticTester`] (a one-shot single-frame injector),
/// this is a real second CAN node: it injects a FirstFrame, waits for the ECU's
/// FlowControl, injects the ConsecutiveFrame, then waits for the ECU's
/// SecurityAccess positive response — exactly the handshake a physical UDS
/// tester would perform over ISO 15765-2.
///
/// The ECU side is driven entirely through the peripheral's *public* API: we
/// drain its `tx_frames` (frames it transmitted in normal mode) and inject our
/// frames via `deliver_rx` (bxCAN) / `receive_frame` (FDCAN). Injection is
/// filter-gated, so a `false` return (filter not yet configured, FIFO full)
/// leaves the FSM parked on the same send to retry next tick.
// -----
/// One step in a UDS tester script: a raw payload to send and the
/// expected response bytes (`None` = `..` wildcard, any byte matches).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UdsStep {
    /// Raw bytes to send to the ECU (before ISO-TP framing).
    pub send: Vec<u8>,
    /// Expected response bytes; `None` entries match any byte.
    pub expect: Vec<Option<u8>>,
    /// Optional expected NRC byte (response 0x7F <sid> <nrc>).
    pub expect_nrc: Option<u8>,
    /// Simulated microseconds to wait after the previous step's response
    /// before sending this request (a real tester's pause after ECUReset).
    pub delay_us: u64,
}

/// One scripted request/response exchange as the tester saw it on the bus.
///
/// This is the tester's own record of what it asserted, stamped with the
/// engine cycle at which the request was accepted by the ECU's CAN controller
/// and the cycle at which the complete (reassembled) response arrived. It is
/// what an evidence report prints; the raw frames live in the bus trace.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct UdsExchange {
    /// Index of the script step.
    pub step: usize,
    /// UDS request payload (before ISO-TP framing).
    pub request: Vec<u8>,
    /// What the step asserts, in script notation (`62 F1 90 ..` or
    /// `NRC 7F 2E 31`).
    pub expected: String,
    /// Reassembled UDS response payload; `None` when none completed.
    pub response: Option<Vec<u8>>,
    /// `true` only when the response matched `expected`.
    pub passed: bool,
    /// Engine cycle at which the request's first frame was accepted.
    pub request_cycle: u64,
    /// Engine cycle at which the full response was reassembled.
    pub response_cycle: Option<u64>,
    /// ISO-TP frames the ECU sent for this response (1 = SingleFrame).
    pub response_frames: usize,
    /// Why the step failed, when it did.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failure: Option<String>,
}

impl UdsStep {
    /// The step's assertion in script notation, for reports.
    pub fn expected_text(&self) -> String {
        if let Some(nrc) = self.expect_nrc {
            return format!(
                "NRC 7F {:02X} {:02X}",
                self.send.first().copied().unwrap_or(0),
                nrc
            );
        }
        self.expect
            .iter()
            .map(|b| b.map_or_else(|| "..".to_string(), |b| format!("{b:02X}")))
            .collect::<Vec<_>>()
            .join(" ")
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CanUdsTesterState {
    /// Need to inject the FirstFrame.
    Start,
    /// FirstFrame sent; waiting for the ECU's FlowControl frame.
    AwaitFc,
    /// ConsecutiveFrame sent; waiting for the ECU's positive response.
    AwaitResp,
    /// Tester sent FlowControl; collecting ECU ConsecutiveFrames until the
    /// declared PDU length is reached (script-driven multi-frame response path).
    AwaitMultiResp,
    /// SecurityAccess positive response observed — handshake complete.
    Done,
    /// Timed out before completion (broken / silent ECU).
    Failed,
}

pub struct CanUdsTester {
    pub id: String,
    /// Name of the connected CAN peripheral (e.g. `bxcan1` / `fdcan1`).
    pub connection: String,
    /// Tester → ECU request id (ISO-TP single physical address). Default 0x111.
    pub request_id: u32,
    /// ECU → tester response id. Default 0x222.
    pub reply_id: u32,
    /// ISO-TP FirstFrame payload injected in state `Start`.
    pub first_frame: Vec<u8>,
    /// ISO-TP ConsecutiveFrame payload injected on FlowControl.
    pub consecutive_frame: Vec<u8>,
    /// Current FSM state. Exposed for tests.
    pub state: CanUdsTesterState,
    /// Ticks elapsed since the tester started; used for the give-up timeout.
    pub ticks: u64,
    /// Tick budget per script step before declaring `Failed` (restarts when a
    /// step passes; a step's `delay_us` pause does not spend it).
    pub max_ticks: u64,
    /// Scripted exchange steps; empty when using legacy hardcoded payloads.
    pub script: Vec<UdsStep>,
    /// Index of the current step in `script`.
    pub step_idx: usize,
    /// Set when a step fails; describes what went wrong.
    pub failure: Option<String>,
    /// PDU accumulator for the script-driven multi-frame ECU response path.
    /// Cleared at the start of each step.
    pub(crate) resp_buf: Vec<u8>,
    /// Declared PDU length from the ECU's FF header (script path only).
    pub(crate) resp_expected_len: usize,
    /// Remaining ConsecutiveFrames to inject for a multi-frame tester request,
    /// populated after the request FF is accepted and the ECU FlowControl is
    /// received (script path only).
    pub(crate) pending_cfs: Vec<Vec<u8>>,
    /// Per-request response timeout (P2 plus the whole transfer), in cycles.
    /// `None` (the default) keeps the old behaviour: only the overall
    /// `max_ticks` budget ends a silent exchange.
    pub response_timeout_cycles: Option<u64>,
    /// How many times a timed-out request is sent again before the tester
    /// fails (script path only). Default 0.
    pub retries: u32,
    /// Retries used so far.
    pub retries_used: u32,
    /// Cycle the current request left the tester.
    pub(crate) step_started_cycle: u64,
    /// Progress for the failure timeline: request sent, reply, timeout, retry.
    pub events: Vec<crate::network::can_bridge::CanTimelineEvent>,
    /// ISO-TP FlowControl the tester answers an ECU FirstFrame with. Default
    /// `30 00 00` (ContinueToSend, BS 0, STmin 0). Configurable so a scenario
    /// can inject a Wait/Overflow FlowControl; an EMPTY value suppresses the
    /// FlowControl entirely (the ECU's N_Bs timeout path).
    pub flow_control: Vec<u8>,
    /// Sequence number the next ECU ConsecutiveFrame must carry.
    pub(crate) resp_next_sn: u8,
    /// Frames received for the response being reassembled.
    pub(crate) resp_frames: usize,
    /// Engine cycle of the current service tick (set by the bus).
    pub(crate) now_cycle: u64,
    /// Engine cycle at which the last step's response completed.
    pub(crate) last_response_cycle: u64,
    /// One record per started script step, in order.
    pub transcript: Vec<UdsExchange>,
}

impl CanUdsTester {
    /// Default tester ↔ ECU ids and ISO-TP payloads for the SecurityAccess
    /// SeedRequest exchange the firmware contract expects.
    pub const DEFAULT_REQUEST_ID: u32 = 0x111;
    pub const DEFAULT_REPLY_ID: u32 = 0x222;
    pub const DEFAULT_FIRST_FRAME: [u8; 8] = [0x10, 0x0B, 0x27, 0x01, 0x5A, 0x11, 0x22, 0x33];
    pub const DEFAULT_CONSECUTIVE_FRAME: [u8; 8] = [0x21, 0x44, 0x55, 0x66, 0x77, 0x88, 0x55, 0x55];
    pub const DEFAULT_FLOW_CONTROL: [u8; 3] = [0x30, 0x00, 0x00];
    const DEFAULT_MAX_TICKS: u64 = 200_000;

    pub fn new(id: String, connection: String) -> Self {
        Self {
            id,
            connection,
            request_id: Self::DEFAULT_REQUEST_ID,
            reply_id: Self::DEFAULT_REPLY_ID,
            first_frame: Self::DEFAULT_FIRST_FRAME.to_vec(),
            consecutive_frame: Self::DEFAULT_CONSECUTIVE_FRAME.to_vec(),
            state: CanUdsTesterState::Start,
            ticks: 0,
            max_ticks: Self::DEFAULT_MAX_TICKS,
            script: Vec::new(),
            step_idx: 0,
            failure: None,
            resp_buf: Vec::new(),
            resp_expected_len: 0,
            pending_cfs: Vec::new(),
            flow_control: Self::DEFAULT_FLOW_CONTROL.to_vec(),
            resp_next_sn: 1,
            resp_frames: 0,
            now_cycle: 0,
            last_response_cycle: 0,
            transcript: Vec::new(),
            response_timeout_cycles: None,
            retries: 0,
            retries_used: 0,
            step_started_cycle: 0,
            events: Vec::new(),
        }
    }

    /// Put one progress event on the tester's timeline lane.
    pub(crate) fn log(&mut self, kind: &str, detail: String) {
        const LIMIT: usize = 10_000;
        if self.events.len() >= LIMIT {
            return;
        }
        self.events
            .push(crate::network::can_bridge::CanTimelineEvent {
                cycle: self.now_cycle,
                t_us: 0.0,
                lane: crate::network::can_bridge::CanTimelineLane::Tester,
                kind: kind.to_string(),
                dir: None,
                source: None,
                id: None,
                dlc: None,
                data: None,
                detail: format!("{}: {detail}", self.id),
            });
    }

    fn hex(bytes: &[u8]) -> String {
        bytes
            .iter()
            .take(16)
            .map(|b| format!("{b:02X}"))
            .collect::<Vec<_>>()
            .join(" ")
            + if bytes.len() > 16 { " .." } else { "" }
    }

    /// The current request got no complete answer in time: send it again
    /// (when retries remain) or fail. Returns `true` when it will retry.
    pub(crate) fn on_response_timeout(&mut self, limit_cycles: u64) -> bool {
        let step = self.step_idx;
        if self.retries_used < self.retries {
            self.retries_used += 1;
            self.log(
                "timeout",
                format!(
                    "step {step}: no complete response within {limit_cycles} cycles \
                     ({} bytes of {} reassembled)",
                    self.resp_buf.len(),
                    self.resp_expected_len
                ),
            );
            self.log(
                "retry",
                format!(
                    "step {step}: retry {} of {}",
                    self.retries_used, self.retries
                ),
            );
            self.state = CanUdsTesterState::Start;
            self.pending_cfs.clear();
            self.resp_buf.clear();
            self.resp_expected_len = 0;
            self.resp_next_sn = 1;
            self.resp_frames = 0;
            true
        } else {
            let msg = format!(
                "step {step}: no complete response within {limit_cycles} cycles after {} retr{}",
                self.retries,
                if self.retries == 1 { "y" } else { "ies" }
            );
            self.log("failed", msg.clone());
            self.fail(msg);
            false
        }
    }

    /// True while the current step's `delay_us` pause after the previous
    /// response is still running.
    pub(crate) fn delaying(&self, cpu_hz: u64) -> bool {
        let delay_us = self.script.get(self.step_idx).map_or(0, |s| s.delay_us);
        let delay_cycles = delay_us.saturating_mul(cpu_hz) / 1_000_000;
        self.state == CanUdsTesterState::Start
            && self.now_cycle < self.last_response_cycle.saturating_add(delay_cycles)
    }

    /// Record that the current step's request was accepted by the ECU.
    pub(crate) fn record_request_sent(&mut self) {
        let Some(step) = self.script.get(self.step_idx) else {
            return;
        };
        self.transcript.push(UdsExchange {
            step: self.step_idx,
            request: step.send.clone(),
            expected: step.expected_text(),
            response: None,
            passed: false,
            request_cycle: self.now_cycle,
            response_cycle: None,
            response_frames: 0,
            failure: None,
        });
    }

    /// Mark the tester failed with `msg`, on the tester and on the open
    /// transcript entry.
    pub(crate) fn fail(&mut self, msg: String) {
        if let Some(ex) = self.transcript.last_mut() {
            if ex.step == self.step_idx && ex.response_cycle.is_none() {
                ex.failure = Some(msg.clone());
            }
        }
        self.failure = Some(msg);
        self.state = CanUdsTesterState::Failed;
    }

    /// Build the ISO-TP request frame(s) for `script[step_idx]`.
    /// Single-frame when `send.len() <= 7`; otherwise a FirstFrame followed by
    /// ConsecutiveFrames. The caller sends the first frame and queues the rest
    /// in `pending_cfs` after FlowControl.
    pub(crate) fn build_request_frames(&self) -> Vec<Vec<u8>> {
        let Some(step) = self.script.get(self.step_idx) else {
            return Vec::new();
        };
        let data = &step.send;
        let len = data.len();
        if len <= 7 {
            // Single-frame: [len, payload...]
            let mut frame = Vec::with_capacity(len + 1);
            frame.push(len as u8);
            frame.extend_from_slice(data);
            return vec![frame];
        }
        // Multi-frame: FF then CFs.
        let mut frames = Vec::new();
        // FirstFrame: [0x10 | (len>>8), len & 0xFF, first 6 bytes]
        let mut ff = Vec::with_capacity(8);
        ff.push(0x10 | ((len >> 8) as u8));
        ff.push((len & 0xFF) as u8);
        ff.extend_from_slice(&data[..6.min(len)]);
        frames.push(ff);
        // ConsecutiveFrames
        let mut seq: u8 = 1;
        let mut offset = 6;
        while offset < len {
            let end = (offset + 7).min(len);
            let mut cf = Vec::with_capacity(8);
            cf.push(0x20 | (seq & 0x0F));
            cf.extend_from_slice(&data[offset..end]);
            frames.push(cf);
            seq = seq.wrapping_add(1);
            offset = end;
        }
        frames
    }

    /// Return `true` when `resp` satisfies the match criteria of `step`.
    /// If `step.expect_nrc` is `Some(nrc)`, matches `[0x7F, send[0], nrc]`.
    /// Otherwise compares against `step.expect` element-wise (`None` = any byte),
    /// allowing `resp` to be longer than the pattern (prefix match).
    pub(crate) fn matches(resp: &[u8], step: &UdsStep) -> bool {
        if let Some(nrc) = step.expect_nrc {
            return resp == [0x7F, step.send.first().copied().unwrap_or(0), nrc];
        }
        let pattern = &step.expect;
        if resp.len() < pattern.len() {
            return false;
        }
        pattern
            .iter()
            .zip(resp.iter())
            .all(|(p, b)| p.is_none_or(|expected| expected == *b))
    }

    /// Observe one ECU frame in the **script-driven** path. Returns the payload
    /// to inject next (FlowControl or first pending CF), or `None`. Sets
    /// `state = Done / Failed` when the exchange concludes.
    pub(crate) fn observe_ecu_frame_script(&mut self, id: u32, data: &[u8]) -> Option<Vec<u8>> {
        if id != self.reply_id {
            return None;
        }
        match self.state {
            CanUdsTesterState::AwaitFc => {
                if data.first().map(|b| b & 0xF0) == Some(0x30) {
                    // FlowControl received: signal the next CF to inject.
                    // Do NOT change state here — the injected block in
                    // service_can_uds_testers advances AwaitFc→AwaitResp only
                    // after the last CF has been successfully accepted, draining
                    // pending_cfs one entry per tick.
                    return self.pending_cfs.first().cloned();
                }
                None
            }
            CanUdsTesterState::AwaitResp => {
                let ptype = data.first().map(|b| b & 0xF0).unwrap_or(0xFF);
                if ptype == 0x00 {
                    // ECU SingleFrame response. Two ISO-TP SF encodings:
                    //   * classic: byte0 = 0x0L, length L (1..=7) in the low
                    //     nibble, payload from byte 1.
                    //   * CAN-FD escape: byte0 = 0x00, real length in byte 1,
                    //     payload from byte 2 (used for SF up to 62 bytes on FD
                    //     frames — the ECU runs ISO-TP in FD mode).
                    let b0 = data.first().copied().unwrap_or(0);
                    let (pdu_len, data_off) = if b0 == 0x00 {
                        // CAN-FD escape SF: a length byte must follow.
                        match data.get(1) {
                            Some(&len) => (len as usize, 2),
                            None => {
                                self.fail(format!(
                                    "step {}: malformed FD escape SingleFrame (no length byte)",
                                    self.step_idx
                                ));
                                return None;
                            }
                        }
                    } else {
                        ((b0 & 0x0F) as usize, 1)
                    };
                    // The frame must actually carry the declared payload bytes; a
                    // short/truncated SF is a protocol error, not an empty match.
                    if data.len() < data_off + pdu_len {
                        self.fail(format!(
                            "step {}: truncated SingleFrame (declared {} payload bytes, frame carries {})",
                            self.step_idx,
                            pdu_len,
                            data.len().saturating_sub(data_off)
                        ));
                        return None;
                    }
                    let payload: Vec<u8> = data[data_off..data_off + pdu_len].to_vec();
                    self.resp_frames = 1;
                    self.complete_response(payload);
                } else if ptype == 0x10 {
                    // ECU FirstFrame: start reassembly, send FlowControl.
                    let declared = if data.len() >= 2 {
                        (((data[0] & 0x0F) as usize) << 8) | (data[1] as usize)
                    } else {
                        0
                    };
                    self.resp_expected_len = declared;
                    self.resp_buf.clear();
                    if data.len() > 2 {
                        self.resp_buf.extend_from_slice(&data[2..]);
                    }
                    self.resp_next_sn = 1;
                    self.resp_frames = 1;
                    self.state = CanUdsTesterState::AwaitMultiResp;
                    // FlowControl as configured (default ContinueToSend,
                    // BS 0, STmin 0). Empty = deliberately send none.
                    if self.flow_control.is_empty() {
                        return None;
                    }
                    return Some(self.flow_control.clone());
                }
                None
            }
            CanUdsTesterState::AwaitMultiResp => {
                if data.first().map(|b| b & 0xF0) == Some(0x20) {
                    // ISO 15765-2: SN runs 1..=15 then wraps to 0. A skipped,
                    // repeated or reordered CF corrupts the reassembled PDU,
                    // so it is a protocol failure, not something to paper over.
                    let sn = data[0] & 0x0F;
                    if sn != self.resp_next_sn {
                        self.fail(format!(
                            "step {}: ISO-TP ConsecutiveFrame out of sequence (expected SN {}, got {})",
                            self.step_idx, self.resp_next_sn, sn
                        ));
                        return None;
                    }
                    self.resp_next_sn = (self.resp_next_sn + 1) & 0x0F;
                    self.resp_frames += 1;
                    self.resp_buf
                        .extend_from_slice(data.get(1..).unwrap_or(&[]));
                    if self.resp_buf.len() >= self.resp_expected_len {
                        let payload = self.resp_buf[..self.resp_expected_len].to_vec();
                        self.resp_buf.clear();
                        self.complete_response(payload);
                    }
                }
                None
            }
            _ => None,
        }
    }

    /// Called when a complete PDU has been reassembled. Matches against the
    /// current step and either advances to the next step (or `Done`) or sets
    /// `Failed`.
    pub(crate) fn complete_response(&mut self, payload: Vec<u8>) {
        let Some(step) = self.script.get(self.step_idx) else {
            self.state = CanUdsTesterState::Done;
            return;
        };
        let passed = Self::matches(&payload, step);
        let step_idx = self.step_idx;
        let now = self.now_cycle;
        self.last_response_cycle = now;
        let frames = std::mem::take(&mut self.resp_frames);
        if let Some(ex) = self
            .transcript
            .last_mut()
            .filter(|ex| ex.step == step_idx && ex.response_cycle.is_none())
        {
            ex.response = Some(payload.clone());
            ex.response_cycle = Some(now);
            ex.response_frames = frames;
            ex.passed = passed;
        }
        if passed {
            let detail = format!("step {}: response {}", self.step_idx, Self::hex(&payload));
            self.log("response", detail);
            self.step_idx += 1;
            self.ticks = 0;
            self.resp_buf.clear();
            self.resp_expected_len = 0;
            if self.step_idx >= self.script.len() {
                self.log("done", format!("all {} steps passed", self.script.len()));
                self.state = CanUdsTesterState::Done;
            } else {
                // More steps: the driver will send the next request next tick.
                self.state = CanUdsTesterState::Start;
            }
        } else {
            let msg = if let Some(nrc) = step.expect_nrc {
                format!(
                    "step {}: expected NRC 7F {:02X} {:02X}, got {:02X?}",
                    self.step_idx,
                    step.send.first().copied().unwrap_or(0),
                    nrc,
                    payload
                )
            } else {
                format!(
                    "step {}: expected {:02X?}, got {:02X?}",
                    self.step_idx, step.expect, payload
                )
            };
            self.log("failed", msg.clone());
            if let Some(ex) = self.transcript.last_mut().filter(|ex| ex.step == step_idx) {
                ex.failure = Some(msg.clone());
            }
            self.failure = Some(msg);
            self.state = CanUdsTesterState::Failed;
        }
    }

    pub(crate) fn is_terminal(&self) -> bool {
        matches!(
            self.state,
            CanUdsTesterState::Done | CanUdsTesterState::Failed
        )
    }

    /// Observe one frame the ECU transmitted. Legacy path (empty `script`):
    /// In `AwaitFc` an ISO-TP FlowControl (`(data[0] & 0xF0) == 0x30`) on
    /// `reply_id` returns the ConsecutiveFrame payload to inject; in `AwaitResp`
    /// a SecurityAccess single-frame positive response (`data[0] == 0x06 &&
    /// data[1] == 0x67`) completes the handshake. Returns the payload to inject
    /// next, else `None`.
    ///
    /// When `script` is non-empty, delegates to `observe_ecu_frame_script`
    /// instead so the script-driven logic handles framing and matching.
    pub(crate) fn observe_ecu_frame(&mut self, id: u32, data: &[u8]) -> Option<Vec<u8>> {
        if !self.script.is_empty() {
            return self.observe_ecu_frame_script(id, data);
        }
        if id != self.reply_id {
            return None;
        }
        match self.state {
            CanUdsTesterState::AwaitFc => {
                if data.first().map(|b| b & 0xF0) == Some(0x30) {
                    // FlowControl seen → time to send the ConsecutiveFrame.
                    return Some(self.consecutive_frame.clone());
                }
                None
            }
            CanUdsTesterState::AwaitResp => {
                if data.first() == Some(&0x06) && data.get(1) == Some(&0x67) {
                    self.state = CanUdsTesterState::Done;
                }
                None
            }
            _ => None,
        }
    }
}

/// Deterministic CAN log replay node: an external bus participant that
/// delivers pre-parsed frames into a bxCAN/FDCAN peripheral at scheduled
/// tick offsets. Vendor-neutral by design — candump input only; vendor log
/// formats convert outside core (2026-07-02 replay-showcase spec).
pub struct CanLogPlayer {
    pub id: String,
    /// Name of the connected CAN peripheral (e.g. `bxcan1` / `fdcan1`).
    pub connection: String,
    /// (due_tick, frame), ascending; first frame rebased to tick 0.
    pub frames: Vec<(u64, crate::network::CanFrame)>,
    pub next_idx: usize,
    pub ticks: u64,
    /// Frames accepted by the peripheral.
    pub delivered: u64,
    /// Frames refused (filters closed / FIFO full / CAN not initialized).
    pub dropped: u64,
}

impl CanLogPlayer {
    pub fn from_candump(
        id: String,
        connection: String,
        text: &str,
        ticks_per_second: u64,
    ) -> Result<Self, String> {
        let parsed = crate::network::candump::parse_candump(text)?;
        if parsed.is_empty() {
            return Err(format!("can-player '{id}': log contains no frames"));
        }
        let t0 = parsed[0].0;
        let mut frames: Vec<(u64, crate::network::CanFrame)> = parsed
            .into_iter()
            .map(|(t, f)| {
                (
                    ((t - t0).max(0.0) * ticks_per_second as f64).round() as u64,
                    f,
                )
            })
            .collect();
        frames.sort_by_key(|(t, _)| *t);
        Ok(Self {
            id,
            connection,
            frames,
            next_idx: 0,
            ticks: 0,
            delivered: 0,
            dropped: 0,
        })
    }

    pub fn is_done(&self) -> bool {
        self.next_idx >= self.frames.len()
    }
}

use super::SystemBus;

impl SystemBus {
    pub(crate) fn service_can_diagnostic_testers(&mut self) {
        if self.can_diagnostic_testers.is_empty() {
            return;
        }

        for i in 0..self.can_diagnostic_testers.len() {
            if self.can_diagnostic_testers[i].sent {
                continue;
            }

            let connection = self.can_diagnostic_testers[i].connection.clone();
            let Some(idx) = self.find_peripheral_index_by_name(&connection) else {
                continue;
            };
            let frame = crate::network::CanFrame {
                id: self.can_diagnostic_testers[i].request_id,
                data: self.can_diagnostic_testers[i].request_data.clone(),
                extended: false,
                fd: self.can_diagnostic_testers[i].request_data.len() > 8,
                bitrate_switch: self.can_diagnostic_testers[i].request_data.len() > 8,
                remote: false,
            };
            if self.deliver_to_controller(idx, frame).is_ok() {
                self.can_diagnostic_testers[i].sent = true;
            }
        }
    }

    /// Per-tick service for the stateful ISO-TP/UDS testers. For each tester:
    /// resolve its peripheral by name, drain the ECU's outbound `tx_frames`,
    /// advance the FSM, and inject the next ISO-TP frame (filter-gated) when due.
    ///
    /// Works against both bxCAN (`deliver_rx`) and FDCAN (`receive_frame`); the
    /// downcast picks whichever is wired. A filtered/dropped injection (return
    /// `false`) leaves the FSM parked on the same send so it retries next tick —
    /// important on the first ticks before the ECU has configured its filter.
    pub(crate) fn service_can_uds_testers(&mut self) {
        if self.can_uds_testers.is_empty() {
            return;
        }

        for i in 0..self.can_uds_testers.len() {
            if self.can_uds_testers[i].is_terminal() {
                continue;
            }

            self.can_uds_testers[i].now_cycle = self.current_cycle;
            // A step's scripted pause (e.g. after ECUReset) is not waiting on
            // the ECU, so it does not spend the timeout budget.
            let cpu_hz = self.cpu_hz;
            // Timeout guard so a broken/silent ECU never hangs the sim. The
            // budget is per step: it restarts when a step passes.
            if !self.can_uds_testers[i].delaying(cpu_hz) {
                self.can_uds_testers[i].ticks += 1;
            }
            if self.can_uds_testers[i].ticks > self.can_uds_testers[i].max_ticks {
                let t = &mut self.can_uds_testers[i];
                let waiting_for = match t.state {
                    CanUdsTesterState::Start => "the ECU to accept the request",
                    CanUdsTesterState::AwaitFc => "the ECU's FlowControl",
                    CanUdsTesterState::AwaitResp => "the ECU's response",
                    CanUdsTesterState::AwaitMultiResp => {
                        "the ECU's ConsecutiveFrames after the tester's FlowControl"
                    }
                    CanUdsTesterState::Done | CanUdsTesterState::Failed => "nothing",
                };
                let msg = format!(
                    "step {}: timed out after {} tester ticks waiting for {}",
                    t.step_idx, t.max_ticks, waiting_for
                );
                t.log("failed", msg.clone());
                t.fail(msg);
                continue;
            }

            // Per-request response timeout (opt-in): retry or fail.
            if let Some(limit) = self.can_uds_testers[i].response_timeout_cycles {
                let t = &mut self.can_uds_testers[i];
                let waiting = matches!(
                    t.state,
                    CanUdsTesterState::AwaitFc
                        | CanUdsTesterState::AwaitResp
                        | CanUdsTesterState::AwaitMultiResp
                );
                if waiting && self.current_cycle.saturating_sub(t.step_started_cycle) > limit {
                    t.on_response_timeout(limit);
                    continue;
                }
            }

            let connection = self.can_uds_testers[i].connection.clone();
            let Some(idx) = self.find_peripheral_index_by_name(&connection) else {
                continue;
            };
            let bridge = self.can_bridge_index(&connection);

            // Drain the ECU's outbound frames and feed the FSM. `observe_ecu_frame`
            // may return a payload to inject (e.g. the CF unblocked by FlowControl);
            // the actual injection happens below so all controllers share one
            // filter-gated send path.
            let request_id = self.can_uds_testers[i].request_id;
            let mut pending_inject: Option<Vec<u8>> = None;

            // Resolve the peripheral once; reborrow per phase to satisfy the
            // borrow checker (drain, then inject).
            let drained: Vec<crate::network::CanFrame> = if let Some(b) = bridge {
                // The bridge drained the controller this round and applied
                // the CAN-path faults; the tester sees what is left.
                self.take_bridged_tx(b)
            } else {
                self.drain_controller_tx(idx)
            };

            for frame in &drained {
                if let Some(payload) =
                    self.can_uds_testers[i].observe_ecu_frame(frame.id, &frame.data)
                {
                    pending_inject = Some(payload);
                }
            }

            // Decide what (if anything) to inject this tick.
            let has_script = !self.can_uds_testers[i].script.is_empty();
            let to_send: Option<Vec<u8>> = if has_script {
                match self.can_uds_testers[i].state {
                    // Honour the step's pause after the previous response.
                    // (Re-checked here: a response drained this very tick may
                    // just have moved the tester back to `Start`.)
                    CanUdsTesterState::Start if self.can_uds_testers[i].delaying(cpu_hz) => None,
                    CanUdsTesterState::Start => {
                        // Build request frames for the current script step.
                        let frames = self.can_uds_testers[i].build_request_frames();
                        if let Some((first, rest)) = frames.split_first() {
                            // Queue any CFs for later (after FlowControl).
                            self.can_uds_testers[i].pending_cfs = rest.to_vec();
                            Some(first.clone())
                        } else {
                            None
                        }
                    }
                    // Use the observe result when an FC arrived this tick, or
                    // the front of pending_cfs when additional CFs remain from
                    // a previous tick's FC (no new ECU frame → pending_inject
                    // is None but the queue is non-empty).
                    CanUdsTesterState::AwaitFc => pending_inject
                        .or_else(|| self.can_uds_testers[i].pending_cfs.first().cloned()),
                    // ECU sent a FirstFrame this tick; observe_ecu_frame_script
                    // already set state=AwaitMultiResp and returned the FlowControl
                    // in pending_inject. Forward it so the ECU can send its CFs.
                    CanUdsTesterState::AwaitMultiResp => pending_inject,
                    _ => None,
                }
            } else {
                match self.can_uds_testers[i].state {
                    CanUdsTesterState::Start => Some(self.can_uds_testers[i].first_frame.clone()),
                    CanUdsTesterState::AwaitFc => pending_inject,
                    _ => None,
                }
            };

            let Some(payload) = to_send else {
                continue;
            };

            let frame = crate::network::CanFrame::classic(request_id, payload);
            let injected = if let Some(b) = bridge {
                self.deliver_can_external(
                    idx,
                    b,
                    frame,
                    crate::network::can_bridge::CanFrameSource::Tester,
                )
            } else {
                self.deliver_to_controller(idx, frame).is_ok()
            };

            if injected {
                // Advance only on a successful (accepted) injection; otherwise
                // stay parked and retry next tick.
                let has_script = !self.can_uds_testers[i].script.is_empty();
                match self.can_uds_testers[i].state {
                    CanUdsTesterState::Start if has_script => {
                        self.can_uds_testers[i].record_request_sent();
                        let t = &mut self.can_uds_testers[i];
                        t.step_started_cycle = t.now_cycle;
                        let step = t.step_idx;
                        let send = t.script.get(step).map(|s| Self::uds_hex(&s.send));
                        t.log(
                            "request",
                            format!("step {step}: request {}", send.unwrap_or_default()),
                        );
                        // SF (no pending CFs) → go straight to AwaitResp.
                        // FF (pending CFs queued) → go to AwaitFc.
                        if self.can_uds_testers[i].pending_cfs.is_empty() {
                            self.can_uds_testers[i].state = CanUdsTesterState::AwaitResp;
                        } else {
                            self.can_uds_testers[i].state = CanUdsTesterState::AwaitFc;
                        }
                    }
                    CanUdsTesterState::Start => {
                        self.can_uds_testers[i].state = CanUdsTesterState::AwaitFc
                    }
                    CanUdsTesterState::AwaitFc if has_script => {
                        // Pop the CF that was just successfully injected.
                        if !self.can_uds_testers[i].pending_cfs.is_empty() {
                            self.can_uds_testers[i].pending_cfs.remove(0);
                        }
                        // Only advance to AwaitResp once all CFs have been sent.
                        if self.can_uds_testers[i].pending_cfs.is_empty() {
                            self.can_uds_testers[i].state = CanUdsTesterState::AwaitResp;
                        }
                    }
                    CanUdsTesterState::AwaitFc => {
                        self.can_uds_testers[i].state = CanUdsTesterState::AwaitResp
                    }
                    _ => {}
                }
            }
        }
    }

    /// Per-tick service for deterministic CAN log replay nodes. For each
    /// player, advance its tick counter and deliver every due frame
    /// (`due_tick < now`) into the connected peripheral, filter-gated the
    /// same way a real bus would drop unmatched frames.
    /// Put `frame` on the receive path of the CAN controller named
    /// `controller`, as if it had arrived from the bus.
    ///
    /// The frame goes through the controller's own acceptance: the bus clock
    /// must be enabled, the controller out of initialization, and (bxCAN) an
    /// active filter must match, with room in RX FIFO0. An accepted frame is
    /// recorded as `rx` in the bus trace. On a scheduler-driven controller the
    /// wake-ups the arrival arms (the RX interrupt) are collected exactly as
    /// after an MMIO write, so the interrupt reaches the core on the next
    /// advance.
    pub fn inject_can_frame(
        &mut self,
        controller: &str,
        frame: crate::network::CanFrame,
    ) -> Result<(), crate::network::CanInjectError> {
        use crate::network::CanInjectError;
        let idx = self
            .find_peripheral_index_by_name(controller)
            .ok_or(CanInjectError::UnknownPeripheral)?;
        if !self.is_can_controller(idx) {
            return Err(CanInjectError::NotACanController);
        }
        self.deliver_to_controller(idx, frame)
            .map_err(CanInjectError::Rejected)
    }

    pub(crate) fn service_can_log_players(&mut self) {
        if self.can_log_players.is_empty() {
            return;
        }
        for i in 0..self.can_log_players.len() {
            self.can_log_players[i].ticks += 1;
            if self.can_log_players[i].is_done() {
                continue;
            }
            let connection = self.can_log_players[i].connection.clone();
            let Some(idx) = self.find_peripheral_index_by_name(&connection) else {
                continue;
            };
            let now = self.can_log_players[i].ticks;
            while !self.can_log_players[i].is_done()
                && self.can_log_players[i].frames[self.can_log_players[i].next_idx].0 < now
            {
                let j = self.can_log_players[i].next_idx;
                let frame = self.can_log_players[i].frames[j].1.clone();
                let accepted = if let Some(b) = self.can_bridge_index(&connection) {
                    self.deliver_can_external(
                        idx,
                        b,
                        frame,
                        crate::network::can_bridge::CanFrameSource::Player,
                    )
                } else {
                    self.deliver_to_controller(idx, frame).is_ok()
                };
                if accepted {
                    self.can_log_players[i].delivered += 1;
                } else {
                    self.can_log_players[i].dropped += 1;
                }
                self.can_log_players[i].next_idx += 1;
            }
        }
    }

    fn uds_hex(bytes: &[u8]) -> String {
        CanUdsTester::hex(bytes)
    }

    pub(crate) fn yaml_u32(value: Option<&serde_yaml::Value>, default: u32) -> u32 {
        match value {
            Some(serde_yaml::Value::Number(n)) => n.as_u64().map(|v| v as u32).unwrap_or(default),
            Some(serde_yaml::Value::String(s)) => {
                let s = s.trim();
                if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
                    u32::from_str_radix(&hex.replace('_', ""), 16).unwrap_or(default)
                } else {
                    s.replace('_', "").parse::<u32>().unwrap_or(default)
                }
            }
            _ => default,
        }
    }

    pub(crate) fn yaml_bytes(value: Option<&serde_yaml::Value>, default: &[u8]) -> Vec<u8> {
        match value {
            Some(serde_yaml::Value::Sequence(seq)) => seq
                .iter()
                .map(|value| Self::yaml_u32(Some(value), 0) as u8)
                .collect(),
            Some(serde_yaml::Value::String(s)) => s
                .split(|c: char| c.is_ascii_whitespace() || c == ',' || c == ':')
                .filter(|part| !part.is_empty())
                .map(|part| {
                    let part = part.trim();
                    if let Some(hex) = part.strip_prefix("0x").or_else(|| part.strip_prefix("0X")) {
                        match u8::from_str_radix(hex, 16) {
                            Ok(b) => b,
                            Err(_) => {
                                tracing::warn!(
                                    "[uds-tester] malformed send byte {:?}, treating as 0x00",
                                    part
                                );
                                0
                            }
                        }
                    } else {
                        u8::from_str_radix(part, 16)
                            .unwrap_or_else(|_| part.parse::<u8>().unwrap_or(0))
                    }
                })
                .collect(),
            _ => default.to_vec(),
        }
    }

    /// Parse an expect string such as `"51 01 .."` into a mask vector.
    /// `".."` becomes `None` (wildcard); any other token is parsed as a hex
    /// byte and becomes `Some(byte)`.
    pub(crate) fn parse_expect(s: &str) -> Vec<Option<u8>> {
        s.split_ascii_whitespace()
            .map(|tok| {
                if tok == ".." {
                    None
                } else {
                    let hex = tok.trim_start_matches("0x").trim_start_matches("0X");
                    match u8::from_str_radix(hex, 16) {
                        Ok(b) => Some(b),
                        Err(_) => {
                            tracing::warn!(
                                "[uds-tester] malformed expect token {:?}, treating as 0x00",
                                tok
                            );
                            Some(0)
                        }
                    }
                }
            })
            .collect()
    }

    /// Parse an optional YAML `script:` sequence into a `Vec<UdsStep>`.
    pub(crate) fn parse_script(value: Option<&serde_yaml::Value>) -> Vec<UdsStep> {
        let seq = match value {
            Some(serde_yaml::Value::Sequence(s)) => s,
            _ => return Vec::new(),
        };
        seq.iter()
            .map(|entry| {
                let send = Self::yaml_bytes(entry.get("send"), &[]);
                let expect_str = entry.get("expect").and_then(|v| v.as_str()).unwrap_or("");
                let expect = Self::parse_expect(expect_str);
                let expect_nrc = entry
                    .get("expect_nrc")
                    .map(|v| Self::yaml_u32(Some(v), 0) as u8);
                let delay_us = entry
                    .get("delay_us")
                    .map_or(0, |v| Self::yaml_u32(Some(v), 0) as u64);
                UdsStep {
                    send,
                    expect,
                    expect_nrc,
                    delay_us,
                }
            })
            .collect()
    }
}
