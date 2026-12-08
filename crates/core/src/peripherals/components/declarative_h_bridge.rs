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
//! be high.
//!
//! [`HBridge::effort`] is the instantaneous drive from the current pin
//! levels, so during PWM it alternates between the on and off phases.
//!
//! [`HBridge::average_effort_at`] is the duty-weighted drive. Every control
//! input measures its duty (`high / period`) from its own edge timestamps once
//! one full period has been seen. A pin with no complete period yet, or one
//! that has not edged for more than [`STALE_PERIODS`] of its last period,
//! reads as its static level (0 or 1), so plain GPIO direction/enable control
//! gives the same value as `effort()`.
//!
//! Average effort is the mean differential terminal drive,
//! `en_duty * en2_duty * (in1_duty - in2_duty)`; for the IBT-2 that is
//! `RPWM duty - LPWM duty` with both enables high. Two IN PWMs on one timer
//! subtract exactly; enable duties multiply on the assumption that an enable
//! PWM is not phase-locked to an IN PWM. No motor dynamics — this is the
//! commanded mean drive, not shaft speed.

use std::sync::Mutex;

/// A measured duty is trusted for this many of its own periods after the
/// pin's last edge. Past that the pin is treated as held at its level.
pub const STALE_PERIODS: u64 = 2;

/// Edge-timed duty measurement for one control input.
#[derive(Debug, Default, Clone, Copy)]
struct PwmInput {
    level: bool,
    last_rise: Option<u64>,
    last_fall: Option<u64>,
    last_edge: u64,
    /// `(high_cycles, period_cycles)` of the last complete period.
    measured: Option<(u64, u64)>,
}

impl PwmInput {
    fn new(level: bool) -> Self {
        Self {
            level,
            ..Self::default()
        }
    }

    fn edge(&mut self, to: bool, cycle: u64) {
        if to == self.level {
            return;
        }
        if to {
            // A rise closes the period that started at the previous rise.
            if let (Some(rise), Some(fall)) = (self.last_rise, self.last_fall) {
                if rise <= fall && fall <= cycle && cycle > rise {
                    self.measured = Some((fall - rise, cycle - rise));
                }
            }
            self.last_rise = Some(cycle);
        } else {
            self.last_fall = Some(cycle);
        }
        self.level = to;
        self.last_edge = cycle;
    }

    /// Duty in [0, 1] as seen at `now`.
    fn duty_at(&self, now: u64) -> f32 {
        match self.measured {
            Some((high, period))
                if now.saturating_sub(self.last_edge) <= period.saturating_mul(STALE_PERIODS) =>
            {
                (high as f64 / period as f64) as f32
            }
            _ => f32::from(u8::from(self.level)),
        }
    }
}

#[derive(Debug, Default)]
struct State {
    in1: PwmInput,
    in2: PwmInput,
    /// Primary enable (EN / L_EN). High when the pin is absent.
    en: PwmInput,
    /// Second enable (R_EN on IBT-2). High when the pin is absent.
    en2: PwmInput,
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
                en: PwmInput::new(en.is_none()),
                en2: PwmInput::new(en2.is_none()),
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
                state.en = PwmInput::new(high);
            }
            if declared >= 2 && self.en2_pin.is_none() {
                state.en2 = PwmInput::new(high);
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

    /// Instantaneous signed effort in [-1.0, 1.0] from the current levels.
    ///
    /// `f32` is the original published signature; the observer reports this
    /// exact type to downstream UI and oracle code, so it is API, not a
    /// precision choice.
    pub fn effort(&self) -> f32 {
        let s = self.state.lock().unwrap();
        if !(self.powered && s.en.level && s.en2.level) {
            return 0.0;
        }
        // Positive means OUT1/M+ is high relative to OUT2/M-. Equal inputs
        // report zero signed effort; the physical motor model distinguishes
        // the brake and coast drive states.
        match (s.in1.level, s.in2.level) {
            (true, false) => 1.0,
            (false, true) => -1.0,
            _ => 0.0,
        }
    }

    /// Duty-weighted signed effort in [-1.0, 1.0] at simulation cycle `now`
    /// (the same clock the control edges are stamped with).
    pub fn average_effort_at(&self, now: u64) -> f32 {
        let s = self.state.lock().unwrap();
        if !self.powered {
            return 0.0;
        }
        let enable = s.en.duty_at(now) * s.en2.duty_at(now);
        (enable * (s.in1.duty_at(now) - s.in2.duty_at(now))).clamp(-1.0, 1.0)
    }

    /// Measured duty in [0, 1] of the M+ input (IN1 / RPWM) at `now`.
    pub fn in1_duty_at(&self, now: u64) -> f32 {
        self.state.lock().unwrap().in1.duty_at(now)
    }

    /// Measured duty in [0, 1] of the M- input (IN2 / LPWM) at `now`.
    pub fn in2_duty_at(&self, now: u64) -> f32 {
        self.state.lock().unwrap().in2.duty_at(now)
    }

    pub fn is_commanded(&self) -> bool {
        self.state.lock().unwrap().commanded
    }

    pub fn on_gpio_edge(&self, pin: u8, to: bool, sim_cycle: u64) {
        self.on_gpio_sample(pin, to, true, sim_cycle);
    }

    /// Update the electrical level without treating a passive pull as a
    /// command. Active GPIO and device-output edges still mark it commanded.
    fn on_gpio_sample(&self, pin: u8, to: bool, commanded: bool, sim_cycle: u64) {
        let mut s = self.state.lock().unwrap();
        // Several bridge terminals can share one MCU pad (commonly L_EN and
        // R_EN). An edge changes every connected terminal, not only the first.
        if pin == self.in1_pin {
            s.in1.edge(to, sim_cycle);
            s.commanded |= commanded;
        }
        if pin == self.in2_pin {
            s.in2.edge(to, sim_cycle);
            s.commanded |= commanded;
        }
        if self.en_pin == Some(pin) {
            s.en.edge(to, sim_cycle);
            s.commanded |= commanded;
        }
        if self.en2_pin == Some(pin) {
            s.en2.edge(to, sim_cycle);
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

    // ── duty-aware effort ──────────────────────────────────────────────
    // pins: LPWM=1, RPWM=2, L_EN=3, R_EN=4. Period 800 cycles (20 kHz at
    // 16 MHz, the usual Timer1 setting on an Uno driving an IBT-2).
    const PERIOD: u64 = 800;

    fn enabled_ibt2() -> HBridge {
        let m = HBridge::new_ibt2("ibt", 1, 2, Some(3), Some(4));
        m.on_gpio_edge(3, true, 0);
        m.on_gpio_edge(4, true, 0);
        m
    }

    /// Drive `pin` with `periods` full PWM periods of `high` cycles starting
    /// at `start`; returns the cycle of the final rising edge.
    fn pwm(m: &HBridge, pin: u8, start: u64, high: u64, periods: u64) -> u64 {
        for k in 0..periods {
            let t = start + k * PERIOD;
            m.on_gpio_edge(pin, true, t);
            m.on_gpio_edge(pin, false, t + high);
        }
        let end = start + periods * PERIOD;
        m.on_gpio_edge(pin, true, end);
        end
    }

    fn close(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-4
    }

    #[test]
    fn ibt2_rpwm_duty_scales_forward_effort() {
        for (high, want) in [(200, 0.25), (400, 0.5), (600, 0.75)] {
            let m = enabled_ibt2();
            let end = pwm(&m, 2, 100, high, 4);
            let got = m.average_effort_at(end + 10);
            assert!(close(got, want), "RPWM {high}/{PERIOD}: effort {got}");
            assert!(close(m.in1_duty_at(end + 10), want));
            assert!(close(m.in2_duty_at(end + 10), 0.0));
        }
    }

    #[test]
    fn ibt2_lpwm_duty_scales_reverse_effort() {
        let m = enabled_ibt2();
        let end = pwm(&m, 1, 100, 300, 4);
        let got = m.average_effort_at(end + 10);
        assert!(close(got, -0.375), "LPWM 300/800: effort {got}");
    }

    /// Zero and full are the static levels: no edges after the last one.
    #[test]
    fn ibt2_zero_and_full_duty() {
        let m = enabled_ibt2();
        assert_eq!(
            m.average_effort_at(10_000),
            0.0,
            "both PWM low: zero effort"
        );
        m.on_gpio_edge(2, true, 10_000);
        assert_eq!(
            m.average_effort_at(1_000_000),
            1.0,
            "RPWM held high: full forward"
        );
    }

    /// A PWM that stops toggling is held at its final level once the
    /// measurement is stale, not left at the last measured duty.
    #[test]
    fn stopped_pwm_falls_back_to_held_level() {
        let m = enabled_ibt2();
        let end = pwm(&m, 2, 0, 400, 4);
        m.on_gpio_edge(2, false, end + 400);
        assert!(
            close(m.average_effort_at(end + 500), 0.5),
            "still within the period"
        );
        assert_eq!(
            m.average_effort_at(end + 400 + STALE_PERIODS * PERIOD + 1),
            0.0,
            "held low after the PWM stopped"
        );

        let m = enabled_ibt2();
        let end = pwm(&m, 2, 0, 400, 4);
        assert_eq!(
            m.average_effort_at(end + STALE_PERIODS * PERIOD + 1),
            1.0,
            "held high after the PWM stopped"
        );
    }

    /// One enable low disables the bridge whatever the PWM duty.
    #[test]
    fn ibt2_enable_low_overrides_duty() {
        let m = HBridge::new_ibt2("ibt", 1, 2, Some(3), Some(4));
        m.on_gpio_edge(3, true, 0);
        m.on_gpio_edge(4, false, 0);
        let end = pwm(&m, 2, 100, 600, 4);
        assert_eq!(m.average_effort_at(end + 10), 0.0);
    }

    /// RPWM and LPWM on one timer: average terminal voltage is the
    /// difference of the duties, and equal duties cancel.
    #[test]
    fn ibt2_both_pwm_subtract() {
        let m = enabled_ibt2();
        for k in 0..4 {
            let t = 100 + k * PERIOD;
            m.on_gpio_edge(2, true, t);
            m.on_gpio_edge(1, true, t);
            m.on_gpio_edge(1, false, t + 200);
            m.on_gpio_edge(2, false, t + 600);
        }
        let end = 100 + 4 * PERIOD;
        m.on_gpio_edge(2, true, end);
        m.on_gpio_edge(1, true, end);
        assert!(close(m.average_effort_at(end + 10), 0.5), "0.75 - 0.25");

        let tied = HBridge::new_ibt2("tied", 1, 1, Some(3), Some(3));
        tied.on_gpio_edge(3, true, 0);
        let end = pwm(&tied, 1, 100, 600, 4);
        assert_eq!(tied.average_effort_at(end + 10), 0.0);
    }

    /// L298N speed control: static direction, PWM on ENA.
    #[test]
    fn l298n_enable_pwm_scales_effort() {
        let m = HBridge::new("a", 1, 2, Some(3));
        m.on_gpio_edge(2, true, 0); // reverse
        let end = pwm(&m, 3, 100, 200, 4);
        assert!(close(m.average_effort_at(end + 10), -0.25));
    }

    /// `effort()` stays instantaneous while the average follows the duty.
    #[test]
    fn instantaneous_effort_follows_pwm_phase() {
        let m = enabled_ibt2();
        let end = pwm(&m, 2, 100, 200, 4);
        assert_eq!(m.effort(), 1.0, "on phase");
        m.on_gpio_edge(2, false, end + 200);
        assert_eq!(m.effort(), 0.0, "off phase");
        assert!(close(m.average_effort_at(end + 300), 0.25));
    }
}
