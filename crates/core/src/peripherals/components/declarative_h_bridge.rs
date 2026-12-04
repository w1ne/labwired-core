// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

//! Dual-input H-bridge channel twin (L298N / TB6612 / L293D / BTS7960 IBT-2).
//!
//! Tracks IN1/IN2 direction and EN (or PWM) enable level. Exposes a signed
//! "effort" in [-1, +1] for UI/oracle: +1 = forward, -1 = reverse, 0 = brake/coast.
//! IBT-2 / BTS7960 boards use LPWM/RPWM + L_EN/R_EN instead of IN1/IN2/EN:
//! RPWM drives M+ and LPWM drives M-; positive terminal voltage is RPWM high,
//! LPWM low. Reversing the motor leads reverses mechanical direction. Both enables must
//! be high. Digital GPIO edges only for v1 — duty-aware effort is not modelled.
//! No motor dynamics — honest for direction + enable labs.

use std::sync::Mutex;

#[derive(Debug, Default)]
struct State {
    in1: bool,
    in2: bool,
    /// Primary enable (EN / L_EN). True when the pin is absent.
    en: bool,
    /// Second enable (R_EN on IBT-2). True when the pin is absent.
    en2: bool,
    commanded: bool,
}

/// One H-bridge output channel.
#[derive(Debug)]
pub struct HBridge {
    in1_pin: u8,
    in2_pin: u8,
    en_pin: Option<u8>,
    /// Optional second enable (IBT-2 R_EN). When set, effort requires both EN high.
    en2_pin: Option<u8>,
    state: Mutex<State>,
    id: String,
    declared_id: Option<String>,
    /// False when the placement says the bridge has no usable supply
    /// (`powered: false`): its outputs stay off and the effort reads zero.
    powered: bool,
}

impl HBridge {
    pub fn new(id: impl Into<String>, in1: u8, in2: u8, en: Option<u8>) -> Self {
        Self::new_with_enables(id, in1, in2, en, None)
    }

    /// IBT-2 / BTS7960: LPWM/RPWM plus optional L_EN and R_EN (both must be high).
    pub fn new_ibt2(
        id: impl Into<String>,
        lpwm: u8,
        rpwm: u8,
        l_en: Option<u8>,
        r_en: Option<u8>,
    ) -> Self {
        Self::new_with_enables(id, rpwm, lpwm, l_en, r_en)
    }

    /// Two enables (IBT-2 L_EN + R_EN). Private: the descriptor is the one
    /// place that decides which control keys map to which terminal, so callers
    /// build through the attach path instead of choosing pin roles by hand.
    pub(crate) fn new_with_enables(
        id: impl Into<String>,
        in1: u8,
        in2: u8,
        en: Option<u8>,
        en2: Option<u8>,
    ) -> Self {
        Self {
            in1_pin: in1,
            in2_pin: in2,
            en_pin: en,
            en2_pin: en2,
            state: Mutex::new(State {
                // Absent enable pins read as always-on.
                en: en.is_none(),
                en2: en2.is_none(),
                ..State::default()
            }),
            id: id.into(),
            declared_id: None,
            powered: true,
        }
    }

    /// Policy for enable terminals the placement left unwired.
    ///
    /// `declared` is how many enable slots the descriptor actually declared —
    /// its control list beyond the two direction inputs. A declared-but-unwired
    /// terminal follows `high` (a board whose enable is strapped low stays off,
    /// as the hand-written kits did). A slot past `declared` is padding for a
    /// channel the pack never meant to gate, so it keeps the always-on default:
    /// reading it off would hold the outputs disabled for the whole run.
    fn with_absent_enable_high(self, high: bool, declared: usize) -> Self {
        {
            let mut state = self.state.lock().unwrap();
            if declared >= 1 && self.en_pin.is_none() {
                state.en = high;
            }
            if declared >= 2 && self.en2_pin.is_none() {
                state.en2 = high;
            }
        }
        self
    }

    /// Hold the outputs off for the whole run (no usable supply).
    pub fn with_powered(mut self, powered: bool) -> Self {
        self.powered = powered;
        self
    }

    /// Record the `external_devices:` entry this channel was built from.
    ///
    /// One H-bridge declaration builds up to two channel models (`<id>-a`,
    /// `<id>-b`), so [`Self::id`] is NOT the manifest id. Inspect joins a
    /// bus-resident device to its declaration by name, and without this the
    /// channels would report as undeclared hardware on a rig that plainly
    /// declared them.
    pub fn with_declared_id(mut self, declared: impl Into<String>) -> Self {
        self.declared_id = Some(declared.into());
        self
    }

    /// The manifest entry this channel came from, when it came from one.
    pub fn declared_id(&self) -> Option<&str> {
        self.declared_id.as_deref()
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    /// Signed effort in [-1.0, 1.0].
    ///
    /// `f32` is the original published signature; the observer reports this
    /// exact type to downstream UI and oracle code, so it is API, not a
    /// precision choice.
    pub fn effort(&self) -> f32 {
        let s = self.state.lock().unwrap();
        if !(self.powered && s.en && s.en2) {
            return 0.0;
        }
        // Positive means OUT1/M+ is high relative to OUT2/M-. Equal inputs
        // report zero signed effort; the physical motor model distinguishes
        // the brake and coast drive states.
        match (s.in1, s.in2) {
            (true, false) => 1.0,
            (false, true) => -1.0,
            _ => 0.0,
        }
    }

    pub fn is_commanded(&self) -> bool {
        self.state.lock().unwrap().commanded
    }

    pub fn on_gpio_edge(&self, pin: u8, to: bool, _sim_cycle: u64) {
        self.on_gpio_sample(pin, to, true);
    }

    /// Update the electrical level without treating a passive pull as a
    /// command. Active GPIO and device-output edges still mark it commanded.
    fn on_gpio_sample(&self, pin: u8, to: bool, commanded: bool) {
        let mut s = self.state.lock().unwrap();
        // Several bridge terminals can share one MCU pad (commonly L_EN and
        // R_EN). An edge changes every connected terminal, not only the first.
        if pin == self.in1_pin {
            s.in1 = to;
            s.commanded |= commanded;
        }
        if pin == self.in2_pin {
            s.in2 = to;
            s.commanded |= commanded;
        }
        if self.en_pin == Some(pin) {
            s.en = to;
            s.commanded |= commanded;
        }
        if self.en2_pin == Some(pin) {
            s.en2 = to;
            s.commanded |= commanded;
        }
    }
}

impl crate::peripherals::device::GpioObserver for HBridge {
    fn on_pin_change(&self, pin: u8, _from: bool, to: bool, sim_cycle: u64) {
        self.on_gpio_edge(pin, to, sim_cycle);
    }
}

#[path = "declarative_h_bridge/declarative_attach.rs"]
mod attach;
pub(crate) use attach::{attach, parse_device_output_ref, validate_descriptor};

/// An H-bridge board carries two independent motor channels, so ONE
/// declaration builds TWO models (`<id>-a`, `<id>-b`). Each reports its own
/// channel identity as [`model_id`](crate::bus::ObservedDevice::model_id) and
/// both join back to the declaration they came from — neither is anonymous,
/// and neither claims to be the whole board. A single-channel board declares
/// no channel id and is the whole of what was declared.
impl crate::bus::ObservedDevice for HBridge {
    fn manifest_id(&self) -> &str {
        HBridge::declared_id(self).unwrap_or_else(|| self.id())
    }

    fn model_id(&self) -> Option<&str> {
        HBridge::declared_id(self).map(|_| self.id())
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn as_arc_any(self: std::sync::Arc<Self>) -> std::sync::Arc<dyn std::any::Any + Send + Sync> {
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unpowered_bridge_has_no_effort() {
        let m = HBridge::new("m", 2, 3, None).with_powered(false);
        m.on_gpio_edge(2, true, 0);
        assert_eq!(m.effort(), 0.0);
    }

    #[test]
    fn forward_when_in1_high() {
        let m = HBridge::new("a", 1, 2, Some(3));
        m.on_gpio_edge(3, true, 0);
        m.on_gpio_edge(1, true, 1);
        m.on_gpio_edge(2, false, 2);
        assert_eq!(m.effort(), 1.0);
    }

    /// An enable slot the descriptor never declared is padding for an ungated
    /// channel and must stay high, or the bridge would look disabled for the
    /// whole run. A declared-but-unwired enable does follow the board strap.
    #[test]
    fn padding_enable_slots_stay_on_and_declared_unwired_ones_follow_the_strap() {
        let padded = HBridge::new("a", 1, 2, None).with_absent_enable_high(false, 0);
        padded.on_gpio_edge(1, true, 0);
        assert_eq!(padded.effort(), 1.0);

        let strapped_low = HBridge::new("b", 1, 2, None).with_absent_enable_high(false, 1);
        strapped_low.on_gpio_edge(1, true, 0);
        assert_eq!(strapped_low.effort(), 0.0);

        let two_declared = HBridge::new("c", 1, 2, None).with_absent_enable_high(true, 2);
        two_declared.on_gpio_edge(1, true, 0);
        assert_eq!(two_declared.effort(), 1.0);
    }

    #[test]
    fn reverse_when_in2_high() {
        let m = HBridge::new("a", 1, 2, Some(3));
        m.on_gpio_edge(3, true, 0);
        m.on_gpio_edge(1, false, 1);
        m.on_gpio_edge(2, true, 2);
        assert_eq!(m.effort(), -1.0);
    }

    /// Electrical terminal polarity: RPWM high makes M+ positive to M-.
    #[test]
    fn ibt2_forward_when_rpwm_high() {
        // pins: LPWM=1, RPWM=2, L_EN=3, R_EN=4
        let m = HBridge::new_ibt2("ibt", 1, 2, Some(3), Some(4));
        m.on_gpio_edge(3, true, 0);
        m.on_gpio_edge(4, true, 1);
        m.on_gpio_edge(1, false, 2);
        m.on_gpio_edge(2, true, 3);
        assert_eq!(m.effort(), 1.0);
    }

    /// LPWM high makes the opposite terminal positive.
    #[test]
    fn ibt2_reverse_when_lpwm_high() {
        let m = HBridge::new_ibt2("ibt", 1, 2, Some(3), Some(4));
        m.on_gpio_edge(3, true, 0);
        m.on_gpio_edge(4, true, 1);
        m.on_gpio_edge(1, true, 2);
        m.on_gpio_edge(2, false, 3);
        assert_eq!(m.effort(), -1.0);
    }

    /// Both PWM low gives zero signed effort. With both inhibits high the
    /// actual bridge shorts the terminals (brake); the physical motor model
    /// handles that distinction, which this digital observer does not expose.
    #[test]
    fn ibt2_zero_effort_when_both_pwm_low() {
        let m = HBridge::new_ibt2("ibt", 1, 2, Some(3), Some(4));
        m.on_gpio_edge(3, true, 0);
        m.on_gpio_edge(4, true, 1);
        m.on_gpio_edge(1, false, 2);
        m.on_gpio_edge(2, false, 3);
        assert_eq!(m.effort(), 0.0);
    }

    /// Both enables must be high — one low disables the bridge.
    #[test]
    fn ibt2_disabled_when_one_en_low() {
        let m = HBridge::new_ibt2("ibt", 1, 2, Some(3), Some(4));
        m.on_gpio_edge(3, true, 0);
        m.on_gpio_edge(4, false, 1);
        m.on_gpio_edge(1, true, 2);
        assert_eq!(m.effort(), 0.0);
    }
}
