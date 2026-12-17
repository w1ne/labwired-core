// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
//
// This software is released under the MIT License.
// See the LICENSE file in the project root for full license information.

//! Output-compare pins in the PWM waveform modes: what `analogWrite` drives.
//!
//! With `COMnx` set to 2 (non-inverting) or 3 (inverting) in a PWM mode, the
//! waveform generator owns the pad and the `PORTx` latch no longer reaches it
//! (ATmega328P datasheet, sections 15.7, 18.7). The core keeps its own latch
//! in `io`, so firmware reads back what it wrote, and the bus-side port model
//! (which holds the pad level every observer reads) gets the latch with the
//! owned bits replaced by the waveform level.
//!
//! The level is a function of the counter, so it is exact at every
//! instruction boundary however the counter got there:
//! - fast PWM: set at BOTTOM, cleared after the compare match, so high for
//!   `TCNT <= OCR` (duty `(OCR + 1) / (TOP + 1)`; `OCR = TOP` holds it high);
//! - phase-correct PWM: cleared on the match going up, set on the match
//!   going down, so high while `TCNT < OCR`, and at `TCNT == OCR` on the
//!   down slope (duty `OCR / TOP`, period `2 * TOP`). Timer1 and Timer2 (in
//!   WGM 1) count down as on silicon. Timer0 does too on the 1284P, 644P and
//!   168. On other parts Timer0 still counts up and wraps in
//!   phase-correct mode, so its period there is half the silicon's (Arduino
//!   runs Timer0 in fast PWM).
//!
//! Not modelled: `COMnx = 1` (toggle on match), which is stateful, and the
//! non-PWM modes, where the pad keeps following `PORTx`.
//!
//! On the mega parts the 16-bit Timer1/3/4/5 drive their A, B and C units
//! the same way (DS2549 17.9.3, 17.9.4, Tables 17-4 and 17-5), and OC0A and
//! OC1C share PB7 through the output compare modulator (DS2549 section 19).
//! The ATmega328PB drives OC3A/OC4A on PD0/PD1, and OC3B and OC4B share PD2
//! through its modulator (DS40001906C section 22).

use super::timer1::Timer1;
use super::{Avr, AvrModel, AVR_IO_MIRROR_BASE, AVR_PINB, AVR_PIND};
use crate::Bus;

/// Waveform family of a timer's current WGM setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Waveform {
    /// Normal or CTC: the pads follow `PORTx` here.
    NonPwm,
    Fast,
    PhaseCorrect,
}

/// The pad level an output-compare unit drives, or `None` when the unit
/// does not own the pad.
pub(super) fn oc_level(
    wave: Waveform,
    com: u8,
    tcnt: u16,
    down: bool,
    ocr: u16,
    top: u16,
) -> Option<bool> {
    let high = match (wave, com & 0x03) {
        (Waveform::NonPwm, _) | (_, 0) | (_, 1) => return None,
        (Waveform::Fast, _) => tcnt <= ocr,
        (Waveform::PhaseCorrect, _) => ocr >= top || tcnt < ocr || (down && tcnt == ocr),
    };
    Some(if com & 0x03 == 3 { !high } else { high })
}

/// WGM 5 and 7 use OCRnA as TOP on parts with the shared 8-bit counter.
fn wave_8bit(model: AvrModel, a: u8, b: u8, ocra: u8) -> (Waveform, u16) {
    match super::timer8::wgm(a, b) {
        1 => (Waveform::PhaseCorrect, 255),
        3 => (Waveform::Fast, 255),
        5 if model.is_x4_x8() => (Waveform::PhaseCorrect, u16::from(ocra)),
        7 if model.is_x4_x8() => (Waveform::Fast, u16::from(ocra)),
        _ => (Waveform::NonPwm, 255),
    }
}

/// The output-compare units, in the order of [`OcMap::pins`].
const UNITS: usize = 16;

/// Where a part bonds its output-compare pins: the `PORTx` data address of
/// each port slot (0 = no slot) and the `(slot, bit)` of OC0A, OC0B, OC1A,
/// OC1B, OC1C, OC2A, OC2B, OC3A..C, OC4A..C, OC5A..C (`None` = not bonded or
/// no such unit).
pub(super) struct OcMap {
    ports: [u16; PORT_SLOTS],
    pins: [Option<(usize, u8)>; UNITS],
    /// The two units the output compare modulator combines on one pad.
    modulator: Option<(usize, usize)>,
    /// The modulator also gates a single enabled unit: its pad then follows
    /// the unit only while the `PORTx` latch bit is set (328PB).
    modulator_gates_single: bool,
}

/// Port slots of an [`OcMap`].
pub(super) const PORT_SLOTS: usize = 5;

/// PORTx data addresses (PINx + 2).
const PORTB: u16 = AVR_PINB + 2;
const PORTD: u16 = AVR_PIND + 2;
const PORTE: u16 = 0x2E;
const PORTG: u16 = 0x34;
const PORTH: u16 = 0x102;
const PORTL: u16 = 0x10B;

/// Indices in [`OcMap::pins`] of the output compare modulator pairs.
const OC0A: usize = 0;
const OC1C: usize = 4;
const OC3B: usize = 8;
const OC4B: usize = 11;

/// ATmega168 (DS40002074A §1) and 328P pins: OC0A = PD6, OC0B = PD5, OC1A = PB1,
/// OC1B = PB2, OC2A = PB3, OC2B = PD3 (DS40002061B, section 5.1).
const MAP_328P: OcMap = OcMap {
    ports: [PORTB, PORTD, 0, 0, 0],
    pins: [
        Some((1, 6)),
        Some((1, 5)),
        Some((0, 1)),
        Some((0, 2)),
        None,
        Some((0, 3)),
        Some((1, 3)),
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
    ],
    modulator: None,
    modulator_gates_single: false,
};

/// ATmega328PB pins (DS40001906C, section 17.3.3): the 328P pins plus
/// OC3A = PD0, OC4A = PD1 and OC3B = OC4B = PD2, the modulator pad. "For
/// OC3B or OC4B when not using the Output Compare Modulator, PORTD2 must also
/// be set in order to enable the output" (section 19.11.8).
const MAP_328PB: OcMap = OcMap {
    ports: [PORTB, PORTD, 0, 0, 0],
    pins: [
        Some((1, 6)),
        Some((1, 5)),
        Some((0, 1)),
        Some((0, 2)),
        None,
        Some((0, 3)),
        Some((1, 3)),
        Some((1, 0)),
        Some((1, 2)),
        None,
        Some((1, 1)),
        Some((1, 2)),
        None,
        None,
        None,
        None,
    ],
    modulator: Some((OC3B, OC4B)),
    modulator_gates_single: true,
};

/// ATmega644P (DS40002071A §11): OC0A/B on PB3/4, OC1A/B on PD5/4,
/// OC2A/B on PD7/6. Only the 1284P adds OC3A/B on PB6/7 (8059D §12).
const MAP_644P: OcMap = OcMap {
    ports: [PORTB, PORTD, 0, 0, 0],
    pins: [
        Some((0, 3)),
        Some((0, 4)),
        Some((1, 5)),
        Some((1, 4)),
        None,
        Some((1, 7)),
        Some((1, 6)),
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
    ],
    modulator: None,
    modulator_gates_single: false,
};

const MAP_1284P: OcMap = {
    let mut map = MAP_644P;
    map.pins[7] = Some((0, 6));
    map.pins[8] = Some((0, 7));
    map
};

/// ATmega2560 pins (DS2549, section 13.3 "Alternate Port Functions"):
/// OC0A = PB7, OC0B = PG5, OC1A/B/C = PB5/PB6/PB7, OC2A = PB4, OC2B = PH6,
/// OC3A/B/C = PE3/PE4/PE5, OC4A/B/C = PH3/PH4/PH5, OC5A/B/C = PL3/PL4/PL5.
/// On the Arduino Mega: D13, D4, D11, D12, D13, D10, D9, D5, D2, D3, D6, D7,
/// D8, D46, D45, D44.
const MAP_MEGA2560: OcMap = OcMap {
    ports: [PORTB, PORTG, PORTH, PORTE, PORTL],
    pins: [
        Some((0, 7)),
        Some((1, 5)),
        Some((0, 5)),
        Some((0, 6)),
        Some((0, 7)),
        Some((0, 4)),
        Some((2, 6)),
        Some((3, 3)),
        Some((3, 4)),
        Some((3, 5)),
        Some((2, 3)),
        Some((2, 4)),
        Some((2, 5)),
        Some((4, 3)),
        Some((4, 4)),
        Some((4, 5)),
    ],
    modulator: Some((OC0A, OC1C)),
    modulator_gates_single: false,
};

/// ATmega1281: the 2560's pins, but its 64-pin package has no port H or L,
/// so OC2B and the Timer4/Timer5 outputs are not bonded.
const MAP_MEGA1281: OcMap = OcMap {
    ports: [PORTB, PORTG, 0, PORTE, 0],
    pins: [
        Some((0, 7)),
        Some((1, 5)),
        Some((0, 5)),
        Some((0, 6)),
        Some((0, 7)),
        Some((0, 4)),
        None,
        Some((3, 3)),
        Some((3, 4)),
        Some((3, 5)),
        None,
        None,
        None,
        None,
        None,
        None,
    ],
    modulator: Some((OC0A, OC1C)),
    modulator_gates_single: false,
};

/// ATmega32U4 pins (DS7766, section 10.3 "Alternate Port Functions"):
/// OC0A = PB7, OC0B = PD0, OC1A = PB5, OC1B = PB6; there is no Timer2. On the
/// Arduino Leonardo these are D11, D3, D9, D10. OC1C (PB7) and the Timer3 /
/// Timer4 outputs are not modelled.
const MAP_M32U4: OcMap = OcMap {
    ports: [PORTB, PORTD, 0, 0, 0],
    pins: [
        Some((0, 7)),
        Some((1, 0)),
        Some((0, 5)),
        Some((0, 6)),
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
    ],
    modulator: None,
    modulator_gates_single: false,
};

/// What the output-compare units drive, as last pushed to the bus-side port
/// model: per port slot the pads they own and the level there, and the
/// levels of the modulator pair while the output compare modulator combines
/// them on one pad (whose level then also depends on its `PORTx` latch bit).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) struct OcState {
    mask: [u8; PORT_SLOTS],
    level: [u8; PORT_SLOTS],
    modulated: Option<(bool, bool)>,
}

/// The three units of a 16-bit timer: `COMnA` (7:6), `COMnB` (5:4) and, with
/// unit C, `COMnC` (3:2).
fn oc16_levels(t: &Timer1) -> [Option<bool>; 3] {
    let (wave, top) = (t.waveform(), t.top());
    let unit = |shift: u8, ocr: u16| oc_level(wave, t.tccra >> shift, t.tcnt, t.down, ocr, top);
    [
        unit(6, t.ocra),
        unit(4, t.ocrb),
        if t.has_c { unit(2, t.ocrc) } else { None },
    ]
}

impl Avr {
    fn oc_map(&self) -> &'static OcMap {
        match self.model {
            AvrModel::Atmega2560 => &MAP_MEGA2560,
            AvrModel::Atmega1281 => &MAP_MEGA1281,
            AvrModel::Atmega644p => &MAP_644P,
            AvrModel::Atmega1284p => &MAP_1284P,
            AvrModel::Atmega32u4 => &MAP_M32U4,
            AvrModel::Atmega328pb => &MAP_328PB,
            _ => &MAP_328P,
        }
    }

    /// Any `COMnx` bit set on a timer this part has.
    fn any_com(&self) -> bool {
        (self.tccr0a | self.tccr2a) & 0xF0 != 0
            || self.t1.tccra & 0xFC != 0
            || self.t16.t.iter().any(|t| t.tccra & 0xFC != 0)
    }

    /// What the output-compare units own and drive right now.
    fn oc_override(&self) -> OcState {
        let (w0, top0) = wave_8bit(self.model, self.tccr0a, self.tccr0b, self.ocr0a);
        let t0 = u16::from(self.tcnt0);
        let (w2, top2) = wave_8bit(self.model, self.tccr2a, self.tccr2b, self.ocr2a);
        let t2 = u16::from(self.tcnt2);
        let [oc1a, oc1b, oc1c] = oc16_levels(&self.t1);
        let mut levels = [None; UNITS];
        levels[..7].copy_from_slice(&[
            oc_level(
                w0,
                self.tccr0a >> 6,
                t0,
                self.t0_down,
                u16::from(self.ocr0a),
                top0,
            ),
            oc_level(
                w0,
                self.tccr0a >> 4,
                t0,
                self.t0_down,
                u16::from(self.ocr0b),
                top0,
            ),
            oc1a,
            oc1b,
            oc1c,
            oc_level(
                w2,
                self.tccr2a >> 6,
                t2,
                self.t2_down,
                u16::from(self.ocr2a),
                top2,
            ),
            oc_level(
                w2,
                self.tccr2a >> 4,
                t2,
                self.t2_down,
                u16::from(self.ocr2b),
                top2,
            ),
        ]);
        if self.has_timer3() {
            for (k, t) in self.t16.t.iter().enumerate() {
                levels[7 + 3 * k..10 + 3 * k].copy_from_slice(&oc16_levels(t));
            }
        }
        let map = self.oc_map();
        let mut st = OcState::default();
        for (pin, l) in map.pins.iter().zip(levels) {
            if let (Some((port, bit)), Some(l)) = (*pin, l) {
                st.mask[port] |= 1 << bit;
                if l {
                    st.level[port] |= 1 << bit;
                }
            }
        }
        // DS2549 section 19, DS40001906C section 22: with both units enabled
        // on the shared pad, the modulator combines them; the pad level is
        // then resolved against its PORTx latch bit in `port_pad_value`. On
        // the 328PB a disabled unit enters the gate as low.
        if let Some((ia, ic)) = map.modulator {
            let (a, c) = (levels[ia], levels[ic]);
            let both = a.is_some() && c.is_some();
            let gated = map.modulator_gates_single && (a.is_some() || c.is_some());
            if map.pins[ia] == map.pins[ic] && (both || gated) {
                st.modulated = Some((a.unwrap_or(false), c.unwrap_or(false)));
            }
        }
        st
    }

    /// The pad byte the bus-side port model gets for a `PORTx` latch value.
    pub(super) fn port_pad_value(&self, port_addr: u16, latch: u8) -> u8 {
        let map = self.oc_map();
        let Some(i) = map.ports.iter().position(|&p| p == port_addr) else {
            return latch;
        };
        let (mask, mut level) = (self.oc.mask[i], self.oc.level[i]);
        let modulator_pin = map.modulator.and_then(|(_, c)| map.pins[c]);
        if let (Some((a, c)), Some((port, bit))) = (self.oc.modulated, modulator_pin) {
            if port == i {
                // Latch bit 0: AND; latch bit 1: OR (DS2549 19.2, Figure
                // 19-3; DS40001906C 22.2, Figure 22-2).
                let on = if latch & (1 << bit) != 0 {
                    a || c
                } else {
                    a && c
                };
                level = (level & !(1 << bit)) | (u8::from(on) << bit);
            }
        }
        (latch & !mask) | (level & mask)
    }

    /// Push the waveform levels onto the pads after the timers moved. One
    /// bus write per pad change; nothing while no `COMnx` bit is set.
    #[inline]
    pub(super) fn sync_oc_pins(&mut self, bus: &mut dyn Bus) {
        if self.oc == OcState::default() && !self.any_com() {
            return;
        }
        let next = self.oc_override();
        if next == self.oc {
            return;
        }
        let prev = std::mem::replace(&mut self.oc, next);
        let modulator_moved = prev.modulated != next.modulated;
        for (i, &port_addr) in self.oc_map().ports.iter().enumerate() {
            let same = next.mask[i] == prev.mask[i] && next.level[i] == prev.level[i];
            let mod_here = modulator_moved
                && self
                    .oc_map()
                    .modulator
                    .and_then(|(_, c)| self.oc_map().pins[c])
                    .is_some_and(|(p, _)| p == i);
            if port_addr == 0 || (same && !mod_here) {
                continue;
            }
            let latch = self.io[usize::from(port_addr - 0x20)];
            let pad = self.port_pad_value(port_addr, latch);
            // Best-effort like every port mirror write: a chip yaml without
            // the window has no pad to drive.
            let _mirror = bus.write_u8(AVR_IO_MIRROR_BASE + u64::from(port_addr), pad);
        }
        // A timer can drive LOAD without a PORT instruction. Observe the
        // new pad levels without treating this as a software clock write.
        self.sync_spi_cs(bus);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fast_pwm_duty_is_ocr_plus_one_over_256() {
        let high = (0..=255u16)
            .filter(|t| oc_level(Waveform::Fast, 2, *t, false, 200, 0xFF) == Some(true))
            .count();
        assert_eq!(high, 201);
        // OCR = TOP holds the pad high; inverting mode is the complement.
        assert!(
            (0..=255u16).all(|t| oc_level(Waveform::Fast, 2, t, false, 0xFF, 0xFF) == Some(true))
        );
        assert_eq!(
            oc_level(Waveform::Fast, 3, 10, false, 200, 0xFF),
            Some(false)
        );
    }

    #[test]
    fn phase_correct_duty_is_ocr_over_top() {
        // One dual-slope cycle: 0..=255 up, then 254..=1 down (510 clocks).
        let cycle = || {
            (0..=255u16)
                .map(|t| (t, false))
                .chain((1..=254u16).rev().map(|t| (t, true)))
        };
        let high = cycle()
            .filter(|(t, d)| oc_level(Waveform::PhaseCorrect, 2, *t, *d, 200, 0xFF) == Some(true))
            .count();
        assert_eq!(high, 400, "2 * OCR of 2 * TOP clocks");
        let mid = cycle()
            .filter(|(t, d)| oc_level(Waveform::PhaseCorrect, 2, *t, *d, 128, 0xFF) == Some(true))
            .count();
        assert_eq!(mid, 256, "analogWrite(128): 256 of 510");
        assert!(
            cycle().all(|(t, d)| oc_level(Waveform::PhaseCorrect, 2, t, d, 0, 0xFF) == Some(false))
        );
        assert!(cycle()
            .all(|(t, d)| oc_level(Waveform::PhaseCorrect, 2, t, d, 0xFF, 0xFF) == Some(true)));
    }

    /// Timer3 (`t16.t[0]`) and Timer4 (`t16.t[1]`) in 8-bit fast PWM
    /// (WGM 5) with the given `COMnA`/`COMnB` bits, counter at `tcnt`.
    fn atmega_with_t34(chip: &str, com3: u8, com4: u8, tcnt: u16) -> Avr {
        let mut cpu = Avr::for_chip_name(chip);
        for (t, com) in cpu.t16.t.iter_mut().zip([com3, com4]) {
            (t.tccra, t.tccrb, t.tcnt, t.ocra, t.ocrb) = (com | 0x01, 0x08, tcnt, 100, 100);
        }
        cpu.oc = cpu.oc_override();
        cpu
    }

    #[test]
    fn atmega328pb_timer34_units_drive_pd0_pd1_pd2() {
        // COM3A = COM4A = 2: OC3A on PD0, OC4A on PD1, high while TCNT <= OCR.
        let cpu = atmega_with_t34("ATmega328PB-AU", 0x80, 0x80, 50);
        assert_eq!(cpu.port_pad_value(PORTD, 0x00), 0b0000_0011);
        let cpu = atmega_with_t34("ATmega328PB-AU", 0x80, 0x80, 150);
        assert_eq!(cpu.port_pad_value(PORTD, 0x03), 0x00, "units own PD0/PD1");
        // The 328P has no Timer3/Timer4: PORTD passes through.
        let cpu = atmega_with_t34("ATmega328P", 0x80, 0x80, 50);
        assert_eq!(cpu.port_pad_value(PORTD, 0x00), 0x00);
    }

    #[test]
    fn atmega328pb_pd2_modulator_gates_on_portd2() {
        const PD2: u8 = 1 << 2;
        // OC3B alone (COM3B = 2, level high): PORTD2 must be set
        // (DS40001906C 19.11.8).
        let cpu = atmega_with_t34("ATmega328PB-AU", 0x20, 0x00, 50);
        assert_eq!(cpu.port_pad_value(PORTD, 0x00) & PD2, 0);
        assert_eq!(cpu.port_pad_value(PORTD, PD2) & PD2, PD2);
        // OC3B high, OC4B low (inverting): PORTD2 = 0 ANDs, 1 ORs (22.2).
        let cpu = atmega_with_t34("ATmega328PB-AU", 0x20, 0x30, 50);
        assert_eq!(cpu.oc.modulated, Some((true, false)));
        assert_eq!(cpu.port_pad_value(PORTD, 0x00) & PD2, 0);
        assert_eq!(cpu.port_pad_value(PORTD, PD2) & PD2, PD2);
        // Both high: the pad is high under either gate.
        let cpu = atmega_with_t34("ATmega328PB-AU", 0x20, 0x20, 50);
        assert_eq!(cpu.port_pad_value(PORTD, 0x00) & PD2, PD2);
        // OC4B alone takes the same gate as OC3B alone.
        let cpu = atmega_with_t34("ATmega328PB-AU", 0x00, 0x20, 50);
        assert_eq!(cpu.oc.modulated, Some((false, true)));
        assert_eq!(cpu.port_pad_value(PORTD, 0x00) & PD2, 0);
        assert_eq!(cpu.port_pad_value(PORTD, PD2) & PD2, PD2);
        // Both B units disconnected: PD2 follows its PORTD latch.
        let cpu = atmega_with_t34("ATmega328PB-AU", 0x80, 0x80, 50);
        assert_eq!(cpu.oc.modulated, None);
        assert_eq!(cpu.port_pad_value(PORTD, PD2) & PD2, PD2);
        assert_eq!(cpu.port_pad_value(PORTD, 0x00) & PD2, 0);
    }

    #[test]
    fn disconnected_toggle_and_non_pwm_leave_the_pad_to_port() {
        assert_eq!(oc_level(Waveform::Fast, 0, 0, false, 10, 0xFF), None);
        assert_eq!(oc_level(Waveform::Fast, 1, 0, false, 10, 0xFF), None);
        assert_eq!(oc_level(Waveform::NonPwm, 2, 0, false, 10, 0xFF), None);
    }
}
