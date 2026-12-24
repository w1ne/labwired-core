// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

//! Generic MNA devices route through the 64-pin megaAVR profiles into the
//! ATmega1281 / ATmega2561 10-bit ADC. The same two decks already proven on the
//! ATmega328P (`cosim_avr_atmega328p_analog`), the STM32, WCH, nRF52 and
//! micro:bit boards run here unchanged: a Beta-parameter NTC divider and a
//! Shockley diode load line name only `board.analog.<pad>_volts`, and each
//! descriptor's Port F `adc` pin function selects the converter channel.
//!
//! Two things are new on these parts. The pad-to-channel mapping lives in the
//! `pins:` table (`{ type: adc, peripheral: adc, channel: N }` on PF0..PF7)
//! instead of a separate `analog_pins:` block, so the test resolves the channel
//! through `ChipDescriptor::analog_pin_table` — the same table the router reads.
//! And the converter is the mega core's time-based ADC
//! (`cpu/avr/mega_adc.rs`), so the test polls `ADIF` after starting a
//! conversion instead of assuming the data register is ready when the store
//! retires. The ATmega2561 selects the three-byte-PC mega core, so the same
//! instruction sequence also proves the larger part's data map.
//!
//! Both profiles are the bare 64-pin parts at their 16 MHz maximum with a 5 V
//! VCC rail, which is also the AVcc reference, so a full-scale input reads 1023.
//!
//! The imported `simavr-atmega2560` profile is the 100-pin sibling. Its
//! descriptor carries an `analog_pins:` block for all 16 inputs (Port F and
//! Port K). The same decks run there with the diode on PK2 (ADC10), which the
//! firmware sequence reaches only with `ADCSRB.MUX5`.

use crate::common;
use common::root;
use labwired_config::{ChipDescriptor, SystemManifest};
use labwired_core::bus::SystemBus;
use labwired_core::cosim::{CosimSession, CosimSignalValue, RoutingError};
use labwired_core::cpu::avr::Avr;
use labwired_core::Machine;
use std::collections::BTreeMap;
use std::path::Path;

/// `ADCSRA.ADSC` (bit 6) and `ADIF` (bit 4), DS40002211A §24.9.2. `ADIF` is
/// write-one-to-clear, so the same store that starts a conversion also drops
/// the flag the previous one raised.
const ADCSRA_ADSC: u8 = 1 << 6;
const ADCSRA_ADIF: u8 = 1 << 4;

/// Beta-parameter NTC resistance, the model card in the fixture.
fn ntc_resistance_ohms(temperature_c: f64) -> f64 {
    10_000.0 * (3950.0 * (1.0 / (temperature_c + 273.15) - 1.0 / 298.15)).exp()
}

/// Independent Shockley load line at the part's 5 V rail, including the
/// diode's series resistance.
fn diode_load_line_voltage() -> f64 {
    const SUPPLY_V: f64 = 5.0;
    const LIMIT_OHMS: f64 = 1_000.0;
    const DIODE_IS_A: f64 = 2.52e-9;
    const DIODE_N: f64 = 1.752;
    const DIODE_RS_OHMS: f64 = 0.568;
    const THERMAL_V: f64 = 1.380_649e-23 * 300.0 / 1.602_176_634e-19;
    let current_at_junction_voltage =
        |junction_v: f64| DIODE_IS_A * ((junction_v / (DIODE_N * THERMAL_V)).exp() - 1.0);
    let residual = |junction_v: f64| {
        let current = current_at_junction_voltage(junction_v);
        (SUPPLY_V - junction_v - current * DIODE_RS_OHMS) / LIMIT_OHMS - current
    };
    let (mut low, mut high) = (0.0, 1.2);
    for _ in 0..100 {
        let mid = (low + high) / 2.0;
        if residual(mid) > 0.0 {
            low = mid;
        } else {
            high = mid;
        }
    }
    let junction_v = (low + high) / 2.0;
    junction_v + current_at_junction_voltage(junction_v) * DIODE_RS_OHMS
}

fn signal_voltage(session: &CosimSession, path: &str) -> f64 {
    match session.signals().get(path) {
        Some(CosimSignalValue::F64(volts)) => *volts,
        other => panic!("expected solved voltage at {path}, got {other:?}"),
    }
}

/// The AVR conversion the interpreter reports: the router turns volts into
/// `u16` millivolts by rounding, then `cpu/avr/mega_adc.rs` scales by
/// 1024 / AVcc with an integer multiply and divide.
fn expected_adc_count(voltage_v: f64) -> u16 {
    let millivolts = (voltage_v * 1000.0).round() as u32;
    (millivolts * 1024 / 5000).min(1023) as u16
}

/// `ADCSRB.MUX5` (bit 3) selects ADC8..15 on the 100-pin parts
/// (DS40002211A, ADCSRB register description).
const ADCSRB_MUX5: u8 = 1 << 3;

/// `LDI R16, k` (R16 is register d = 0 of the LDI range).
fn ldi_r16(k: u8) -> u16 {
    0xE000 | (u16::from(k & 0xF0) << 4) | u16::from(k & 0x0F)
}

/// `LDI R16,<ADCSRB> ; STS ADCSRB,R16 ; LDI R16,<ADMUX> ; STS ADMUX,R16 ;
/// LDI R17,0xD0 (ADEN|ADSC|ADIF) ; STS ADCSRA,R17 ; RJMP .` — the analogRead
/// start sequence, then the spin a sketch's `analogRead` enters while it
/// waits for the conversion. The `ADIF` bit clears the flag left by the
/// previous conversion on the same store.
fn start_program(channel: u8) -> [u16; 10] {
    assert!(channel < 16, "the mega ADC has single-ended inputs 0..15");
    let adcsrb = if channel >= 8 { ADCSRB_MUX5 } else { 0 };
    // REFS = AVcc, MUX4:0 = the low three channel bits.
    let admux = 0x40 | (channel & 0x07);
    [
        ldi_r16(adcsrb),
        0x9300, // STS (R16), k
        0x007B, //   ADCSRB
        ldi_r16(admux),
        0x9300, // STS (R16), k
        0x007C, //   ADMUX
        0xED10, // LDI R17, 0xD0 (ADEN|ADSC|ADIF)
        0x9310, // STS (R17), k
        0x007A, //   ADCSRA
        0xCFFF, // RJMP .
    ]
}

/// `LDS R18,ADCL ; LDS R19,ADCH ; RJMP .` — read the result the way firmware
/// does, low byte first so the ADCL read does not lock ADCH out.
const READ_PROGRAM: [u16; 5] = [
    0x9120, // LDS R18, k
    0x0078, //   ADCL
    0x9130, // LDS R19, k
    0x0079, //   ADCH
    0xCFFF, // RJMP .
];

/// DS40002211A Table 2-1: Port F carries ADC0..7 on every package.
const PORT_F_PADS: [(&str, u8); 8] = [
    ("PF0", 0),
    ("PF1", 1),
    ("PF2", 2),
    ("PF3", 3),
    ("PF4", 4),
    ("PF5", 5),
    ("PF6", 6),
    ("PF7", 7),
];

/// Atmel-42719C pin configurations: the ATmega1284P carries ADC0..7 on Port A.
const PORT_A_PADS: [(&str, u8); 8] = [
    ("PA0", 0),
    ("PA1", 1),
    ("PA2", 2),
    ("PA3", 3),
    ("PA4", 4),
    ("PA5", 5),
    ("PA6", 6),
    ("PA7", 7),
];

/// The 100-pin package adds ADC8..15 on Port K.
const PORT_F_K_PADS: [(&str, u8); 16] = [
    ("PF0", 0),
    ("PF1", 1),
    ("PF2", 2),
    ("PF3", 3),
    ("PF4", 4),
    ("PF5", 5),
    ("PF6", 6),
    ("PF7", 7),
    ("PK0", 8),
    ("PK1", 9),
    ("PK2", 10),
    ("PK3", 11),
    ("PK4", 12),
    ("PK5", 13),
    ("PK6", 14),
    ("PK7", 15),
];

const MEGA64_DECK_1281: &str = "examples/atmega1281-io/analog-ntc-diode-system.yaml";
const MEGA64_DECK_2561: &str = "examples/atmega2561-io/analog-ntc-diode-system.yaml";

struct MegaProfile {
    system: &'static str,
    deck: &'static str,
    first_io: &'static str,
    /// The descriptor's whole pad -> channel table.
    pads: &'static [(&'static str, u8)],
    /// The pad each deck publishes on, and the channel firmware must select.
    ntc: (&'static str, u8),
    diode: (&'static str, u8),
    /// A channel no deck or fixture drives.
    idle: u8,
}

fn signal_path(pad: &str) -> String {
    format!("board.analog.{}_volts", pad.to_ascii_lowercase())
}

struct Bench {
    machine: Machine<Avr>,
    session: CosimSession,
}

impl Bench {
    /// Load one mega profile and overlay the generic decks, with the NTC and
    /// diode probes published on the profile's own pads. `first_io` names the
    /// profile's own first `board_io` entry, so the overlay cannot silently
    /// drop it.
    fn new(profile_under_test: &MegaProfile) -> Self {
        let &MegaProfile {
            system,
            deck,
            first_io,
            ..
        } = profile_under_test;
        let system_path = root(system);
        let mut profile = SystemManifest::from_file(&system_path)
            .unwrap_or_else(|e| panic!("load {system} profile: {e}"));
        assert_eq!(
            profile.board_io.first().map(|io| io.id.as_str()),
            Some(first_io),
            "{system} keeps its own board_io bindings"
        );

        let analog = SystemManifest::from_file(root(deck))
            .unwrap_or_else(|e| panic!("load generic decks {deck}: {e}"));
        assert!(
            analog.external_devices.is_empty(),
            "the generic decks add no external device"
        );
        profile.cosim_models = analog.cosim_models;
        for model in &mut profile.cosim_models {
            let (probe, pad) = match model.id.as_str() {
                "ntc_divider" => ("v_sense", profile_under_test.ntc.0),
                "diode_load_line" => ("v_diode", profile_under_test.diode.0),
                other => panic!("unexpected deck model {other}"),
            };
            let previous = model.outputs.insert(probe.to_string(), signal_path(pad));
            assert!(previous.is_some(), "{} has no {probe} output", model.id);
        }

        let chip_path = system_path.parent().unwrap().join(&profile.chip);
        let chip = ChipDescriptor::from_file(&chip_path)
            .unwrap_or_else(|e| panic!("load {system} descriptor: {e}"));
        let pads = chip.analog_pin_table();
        let mapped: BTreeMap<&str, (&str, u8)> = pads
            .iter()
            .map(|(pad, pin)| (pad.as_str(), (pin.peripheral.as_str(), pin.channel)))
            .collect();
        let expected: BTreeMap<&str, (&str, u8)> = profile_under_test
            .pads
            .iter()
            .map(|(pad, channel)| (*pad, ("adc", *channel)))
            .collect();
        assert_eq!(
            mapped, expected,
            "{system}: the pad table is the package's bonded analog inputs"
        );

        let bus = SystemBus::from_config(&chip, &profile)
            .unwrap_or_else(|e| panic!("build {system} bus: {e}"));
        let mut cpu = Avr::for_chip_name(&chip.name);
        cpu.load_words(0, &start_program(0));
        let machine = Machine::new(cpu, bus);
        let session = CosimSession::new(&profile.cosim_models, Path::new("."), &machine.bus)
            .unwrap_or_else(|e| panic!("build {system} co-simulation: {e}"))
            .unwrap_or_else(|| panic!("{system} deck carries both analog devices"));
        assert_eq!(
            session.binding_errors(),
            &[] as &[RoutingError],
            "{system} generic netlists must resolve through the profile's pads"
        );
        Self { machine, session }
    }

    /// One firmware conversion of `channel`: start it, poll `ADIF` the way a
    /// sketch's `analogRead` busy-wait does, then read ADCL/ADCH.
    fn convert(&mut self, channel: u8) -> (u16, u8) {
        self.machine.cpu.load_words(0, &start_program(channel));
        self.machine.cpu.pc = 0;
        // The previous conversion left ADIF set, so the wait is two-phase: the
        // start store drops ADIF and raises ADSC, then the conversion clears
        // ADSC and raises ADIF. Polling ADIF alone would read the last result.
        let mut started = false;
        let mut completed = false;
        for _ in 0..502 {
            self.machine.step().expect("execute one AVR instruction");
            let adcsra = self.machine.cpu.adcsra;
            started |= adcsra & ADCSRA_ADSC != 0;
            if started && adcsra & ADCSRA_ADIF != 0 {
                completed = true;
                break;
            }
        }
        assert!(
            completed,
            "ADC{channel}: the conversion must raise ADIF within 500 instructions"
        );
        assert_eq!(
            self.machine.cpu.adcsra & ADCSRA_ADSC,
            0,
            "ADC{channel}: ADSC clears when the conversion ends"
        );

        self.machine.cpu.load_words(0, &READ_PROGRAM);
        self.machine.cpu.pc = 0;
        for _ in 0..2 {
            self.machine.step().expect("execute one AVR instruction");
        }
        let cpu = &self.machine.cpu;
        let code = u16::from(cpu.r[18]) | (u16::from(cpu.r[19]) << 8);
        (code, cpu.adcsra)
    }
}

/// Run the NTC and diode decks on one profile across three temperatures and
/// compare what firmware reads from ADCL/ADCH with the solved node voltages.
fn assert_decks_reach_the_adc(profile: &MegaProfile) {
    let system = profile.system;
    let (ntc_pad, ntc_channel) = profile.ntc;
    let (diode_pad, diode_channel) = profile.diode;
    let expected_diode_v = diode_load_line_voltage();
    let mut bench = Bench::new(profile);
    let mut cycles = 0;
    let mut samples = Vec::new();

    for temperature_c in [-20.0_f64, 25.0, 85.0] {
        bench
            .session
            .set_signal_number("ui.ntc.temperature_c", temperature_c)
            .expect("set generic NTC temperature");
        cycles += bench.session.cycles_until_boundary(cycles);
        let (steps, errors) = bench
            .session
            .advance_to(cycles, &mut bench.machine.bus)
            .expect("solve and route both analog netlists");
        assert_eq!(steps.len(), 2, "both netlists cross the 1 us boundary");
        assert!(errors.is_empty(), "unexpected route errors: {errors:?}");

        let ntc_v = signal_voltage(&bench.session, &signal_path(ntc_pad));
        let expected_ntc_v = 5.0 * 10_000.0 / (ntc_resistance_ohms(temperature_c) + 10_000.0);
        assert!(
            (ntc_v - expected_ntc_v).abs() < 1e-9,
            "{system}: at {temperature_c} C the Beta divider should be \
             {expected_ntc_v} V, got {ntc_v} V"
        );
        let diode_v = signal_voltage(&bench.session, &signal_path(diode_pad));
        assert!(
            (diode_v - expected_diode_v).abs() < 2e-5,
            "{system}: the Shockley diode load line should be {expected_diode_v} V, \
             got {diode_v} V"
        );

        let (ntc_code, status) = bench.convert(ntc_channel);
        assert_eq!(
            ntc_code,
            expected_adc_count(ntc_v),
            "{system}: firmware ADCL/ADCH on ADC{ntc_channel} must report the solved NTC voltage"
        );
        assert_ne!(
            status & ADCSRA_ADIF,
            0,
            "{system}: ADIF stays readable after the result is latched"
        );
        let (diode_code, _) = bench.convert(diode_channel);
        assert_eq!(
            diode_code,
            expected_adc_count(diode_v),
            "{system}: firmware ADCL/ADCH on ADC{diode_channel} must report the solved diode voltage"
        );

        // The idle channel has no deck. The `avr_adc` model's documented
        // undriven level is mid-rail, 2500 mV against the 5 V AVcc -> 512, so
        // a nonzero neighbour code proves the routed inputs did not bleed
        // sideways.
        let (floating, _) = bench.convert(profile.idle);
        assert_eq!(
            floating, 512,
            "{system}: an unrouted ADC{} must keep the model's mid-rail default",
            profile.idle
        );

        samples.push((temperature_c, ntc_v, ntc_code));
    }

    assert!(
        samples[2].1 > samples[1].1 && samples[1].1 > samples[0].1,
        "{system}: the divider voltage rises with NTC temperature: {samples:?}"
    );
    assert!(
        samples[2].2 > samples[1].2 && samples[1].2 > samples[0].2,
        "{system}: ADC counts track the solved temperature-dependent voltage: {samples:?}"
    );
    assert_eq!(
        samples[1].2, 512,
        "{system}: the 25 C NTC divider is exactly half scale on 5 V AVcc"
    );
}

#[test]
fn mega64_ntc_and_diode_netlists_reach_pf0_pf1_adc_end_to_end() {
    for (system, deck) in [
        ("configs/systems/atmega1281.yaml", MEGA64_DECK_1281),
        ("configs/systems/atmega2561.yaml", MEGA64_DECK_2561),
    ] {
        assert_decks_reach_the_adc(&MegaProfile {
            system,
            deck,
            first_io: "status_led",
            pads: &PORT_F_PADS,
            ntc: ("PF0", 0),
            diode: ("PF1", 1),
            idle: 2,
        });
    }
}

/// The imported simavr ATmega1281 profile has its own descriptor with an
/// `analog_pins:` block for Port F. The diode sits on PF6 (ADC6) so the
/// conversion does not depend on the two lowest mux codes alone.
#[test]
fn simavr_atmega1281_ntc_and_diode_reach_adc0_and_adc6_end_to_end() {
    assert_decks_reach_the_adc(&MegaProfile {
        system: "configs/systems/onboarding/simavr-atmega1281.yaml",
        deck: MEGA64_DECK_1281,
        first_io: "status_led",
        pads: &PORT_F_PADS,
        ntc: ("PF0", 0),
        diode: ("PF6", 6),
        idle: 2,
    });
}

/// The imported simavr ATmega1280 profile: the 100-pin part runs on the
/// ATmega1281 CPU model, so this proves that model honours `ADCSRB.MUX5` on a
/// package that bonds Port K. The NTC lands on PK7 (ADC15) and the diode on
/// PF3 (ADC3). ADC15 and the idle ADC7 share MUX4:0 = 7 and differ only in
/// MUX5, so the mid-rail ADC7 reading proves the Port K pad did not alias
/// onto the low bank.
#[test]
fn simavr_atmega1280_ntc_and_diode_reach_mux5_adc15_and_adc3_end_to_end() {
    assert_decks_reach_the_adc(&MegaProfile {
        system: "configs/systems/onboarding/simavr-atmega1280.yaml",
        deck: MEGA64_DECK_2561,
        first_io: "status_led",
        pads: &PORT_F_K_PADS,
        ntc: ("PK7", 15),
        diode: ("PF3", 3),
        idle: 7,
    });
}

/// The imported simavr ATmega2560 profile: the NTC lands on PF1 (ADC1) and the
/// diode on PK2 (ADC10). ADC10 and ADC2 share MUX4:0 = 2 and differ only in
/// `ADCSRB.MUX5`, so the idle ADC2 reading proves the conversion honours MUX5
/// and the router did not alias the Port K pad onto the low bank. The
/// profile's own fixture potentiometers sit on ADC8 and ADC9, which no deck
/// uses.
#[test]
fn simavr_atmega2560_ntc_and_diode_reach_adc1_and_mux5_adc10_end_to_end() {
    assert_decks_reach_the_adc(&MegaProfile {
        system: "configs/systems/onboarding/simavr-atmega2560.yaml",
        deck: MEGA64_DECK_2561,
        first_io: "status_led",
        pads: &PORT_F_K_PADS,
        ntc: ("PF1", 1),
        diode: ("PK2", 10),
        idle: 2,
    });
}

/// The ATmega1284P has its analog inputs on Port A, not Port F. The NTC sits
/// on PA1 (ADC1) and the diode on PA6 (ADC6), clear of the PA0 status LED.
#[test]
fn atmega1284p_ntc_and_diode_reach_port_a_adc1_and_adc6_end_to_end() {
    assert_decks_reach_the_adc(&MegaProfile {
        system: "configs/systems/atmega1284p.yaml",
        deck: MEGA64_DECK_1281,
        first_io: "status_led",
        pads: &PORT_A_PADS,
        ntc: ("PA1", 1),
        diode: ("PA6", 6),
        idle: 2,
    });
}
