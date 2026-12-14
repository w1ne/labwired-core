// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

//! Generic MNA devices route through AVR profiles into the ATmega328P's 10-bit
//! ADC. The same two decks already proven on the STM32, WCH, nRF52 and
//! micro:bit boards (`cosim_nucleo_f103rb_analog`, `cosim_ch32v003_analog`,
//! `cosim_nrf52840_family_analog`) run here unchanged: a Beta-parameter NTC
//! divider and a Shockley diode load line name only `board.analog.<pad>_volts`,
//! and the ATmega328P descriptor's `analog_pins:` map selects the ADC channel.
//!
//! This is the first mixed-signal coverage on an AVR core and the first at a
//! 5 V AVcc reference. The conversion still runs through the interpreter's own
//! ADMUX/ADCSRA/ADCL/ADCH handling (`cpu/avr.rs`), so the test executes the
//! register sequence firmware executes rather than poking a model setter.
//! Three unrelated profiles share the chip map: the Arduino Uno (DIP-28, A0/A1
//! only), the Arduino Nano (TQFP, A0..A7) and the CONTROLLINO MINI.
//!
//! The imported simavr ATmega48, 88, 168, 328 and 328PB profiles under
//! `configs/systems/onboarding/` each have their own chip descriptor with the
//! same family pad map and ADC register addresses (Microchip DS40002061).
//! They run the same decks, each on the CPU model its descriptor names.
//!
//! The imported simavr ATmega164, 324, 644 and 1284P profiles are the 40/44-pin
//! family: the same converter registers, with ADC0..ADC7 on Port A. The decks
//! are the same netlists with their probes published on PA0 and PA1.
//!
//! The imported simavr ATmega8, 16 and 32 profiles are the classic parts. Their
//! converter has the same bits, but ADCL/ADCH/ADCSRA/ADMUX sit in the I/O
//! file at 0x24..0x27, so the firmware sequence stores to those addresses.
//! The ATmega8 bonds ADC0..5 on Port C, the ATmega16/32 ADC0..7 on Port A and
//! the 64-pin ATmega128 ADC0..7 on Port F.
//!
//! The imported simavr ATmega169P profile has the 328P's extended-I/O
//! registers and ADC0..7 on Port F. The ATtiny1634 has its own register
//! file at 0x20..0x24 and ADC0..11 on PA3..PA7, PB0..PB3 and PC0..PC2.
//! The ATmega16M1/64M1 keep the 328P registers with ADC0..10 spread over
//! ports B, C, D and E.
//! The ATmega128RFA1/RFR2 keep the 328P registers with ADC0..7 on Port F,
//! but their converter runs from the 1.8 V AVDD regulator: the same decks run
//! from a 1.8 V rail and convert against AVDD.

use crate::common;
use common::root;
use labwired_config::{ChipDescriptor, SystemManifest};
use labwired_core::bus::SystemBus;
use labwired_core::cosim::{CosimSession, CosimSignalValue, RoutingError};
use labwired_core::cpu::avr::Avr;
use labwired_core::Machine;
use std::path::Path;

const SIMAVR_MEGA48: &str = "configs/systems/onboarding/simavr-atmega48.yaml";
const SIMAVR_MEGA88: &str = "configs/systems/onboarding/simavr-atmega88.yaml";
const SIMAVR_MEGA168: &str = "configs/systems/onboarding/simavr-atmega168.yaml";
const SIMAVR_MEGA328: &str = "configs/systems/onboarding/simavr-atmega328.yaml";
const SIMAVR_MEGA328PB: &str = "configs/systems/onboarding/simavr-atmega328pb.yaml";

const SIMAVR_MEGA164: &str = "configs/systems/onboarding/simavr-atmega164.yaml";
const SIMAVR_MEGA324: &str = "configs/systems/onboarding/simavr-atmega324.yaml";
const SIMAVR_MEGA644: &str = "configs/systems/onboarding/simavr-atmega644.yaml";
const SIMAVR_MEGA1284P: &str = "configs/systems/onboarding/simavr-atmega1284p.yaml";

const SIMAVR_MEGA8: &str = "configs/systems/onboarding/simavr-atmega8.yaml";
const SIMAVR_MEGA16: &str = "configs/systems/onboarding/simavr-atmega16.yaml";
const SIMAVR_MEGA32: &str = "configs/systems/onboarding/simavr-atmega32.yaml";
const SIMAVR_MEGA128: &str = "configs/systems/onboarding/simavr-atmega128.yaml";
const SIMAVR_TINY13: &str = "configs/systems/onboarding/simavr-attiny13.yaml";
const SIMAVR_TINY25: &str = "configs/systems/onboarding/simavr-attiny25.yaml";
const SIMAVR_TINY45: &str = "configs/systems/onboarding/simavr-attiny45.yaml";
const SIMAVR_TINY85: &str = "configs/systems/onboarding/simavr-attiny85.yaml";
const SIMAVR_TINY24: &str = "configs/systems/onboarding/simavr-attiny24.yaml";
const SIMAVR_TINY44: &str = "configs/systems/onboarding/simavr-attiny44.yaml";
const SIMAVR_TINY84: &str = "configs/systems/onboarding/simavr-attiny84.yaml";
const SIMAVR_MEGA169P: &str = "configs/systems/onboarding/simavr-atmega169p.yaml";
const SIMAVR_TINY1634: &str = "configs/systems/onboarding/simavr-attiny1634.yaml";
const SIMAVR_MEGA16M1: &str = "configs/systems/onboarding/simavr-atmega16m1.yaml";
const SIMAVR_MEGA64M1: &str = "configs/systems/onboarding/simavr-atmega64m1.yaml";
const SIMAVR_MEGA128RFA1: &str = "configs/systems/onboarding/simavr-atmega128rfa1.yaml";
const SIMAVR_MEGA128RFR2: &str = "configs/systems/onboarding/simavr-atmega128rfr2.yaml";

/// Data-space addresses of ADMUX, ADCSRA, ADCL and ADCH.
struct AdcRegs {
    admux: u16,
    adcsra: u16,
    adcl: u16,
    adch: u16,
}

/// The 328P-layout extended I/O registers (DS40002061 §24.9).
const EXTENDED_IO_ADC: AdcRegs = AdcRegs {
    admux: 0x7C,
    adcsra: 0x7A,
    adcl: 0x78,
    adch: 0x79,
};

/// The classic I/O-file registers (ATmega8 DS2486, ATmega16 DS2466,
/// ATmega32 DS2503, ATmega128 DS2467, "Register Summary").
const CLASSIC_IO_ADC: AdcRegs = AdcRegs {
    admux: 0x27,
    adcsra: 0x26,
    adcl: 0x24,
    adch: 0x25,
};

/// The ATtiny1634 register file (Atmel-8303H, "Register Summary"): ADCL
/// 0x20, ADCH 0x21, ADCSRA 0x23, ADMUX 0x24.
const TINY1634_ADC: AdcRegs = AdcRegs {
    admux: 0x24,
    adcsra: 0x23,
    adcl: 0x20,
    adch: 0x21,
};

/// Where a package family bonds its ADC inputs. The decks drive ADC0 and
/// ADC1 on every family; only the pad names differ.
struct Family {
    /// The descriptor's complete ADC map, in pad-name order.
    pads: &'static [(&'static str, u8)],
    /// The pads of ADC0 (NTC divider) and ADC1 (diode load line).
    ntc_pad: &'static str,
    diode_pad: &'static str,
    regs: AdcRegs,
    /// The ADMUX REFS bits that select the analog supply as reference.
    refs_vcc: u8,
    /// The analog supply: the decks' rail and the conversion reference.
    supply_mv: u32,
}

/// ATmega48/88/168/328 (Microchip DS40002061): Port C, plus the two
/// dedicated analog pins of the 32-lead packages.
const MEGA_X8: Family = Family {
    pads: &[
        ("ADC6", 6),
        ("ADC7", 7),
        ("PC0", 0),
        ("PC1", 1),
        ("PC2", 2),
        ("PC3", 3),
        ("PC4", 4),
        ("PC5", 5),
    ],
    ntc_pad: "PC0",
    diode_pad: "PC1",
    regs: EXTENDED_IO_ADC,
    refs_vcc: 0x40,
    supply_mv: 5000,
};

/// ATmega164/324/644/1284 (Microchip DS40002070, "Pin Configurations"):
/// PA0..PA7 = ADC0..ADC7.
const MEGA_X4: Family = Family {
    pads: &[
        ("PA0", 0),
        ("PA1", 1),
        ("PA2", 2),
        ("PA3", 3),
        ("PA4", 4),
        ("PA5", 5),
        ("PA6", 6),
        ("PA7", 7),
    ],
    ntc_pad: "PA0",
    diode_pad: "PA1",
    regs: EXTENDED_IO_ADC,
    refs_vcc: 0x40,
    supply_mv: 5000,
};

/// ATmega8 (Microchip DS2486, "Pin Configurations"): PC0..PC5 = ADC0..ADC5.
/// ADC6/7 of the TQFP/MLF packages have no port pin.
const MEGA8: Family = Family {
    pads: &[
        ("PC0", 0),
        ("PC1", 1),
        ("PC2", 2),
        ("PC3", 3),
        ("PC4", 4),
        ("PC5", 5),
    ],
    ntc_pad: "PC0",
    diode_pad: "PC1",
    regs: CLASSIC_IO_ADC,
    refs_vcc: 0x40,
    supply_mv: 5000,
};

/// ATmega16/32 (Microchip DS2466/DS2503, "Pin Configurations"):
/// PA0..PA7 = ADC0..ADC7.
const MEGA16_32: Family = Family {
    pads: MEGA_X4.pads,
    ntc_pad: "PA0",
    diode_pad: "PA1",
    regs: CLASSIC_IO_ADC,
    refs_vcc: 0x40,
    supply_mv: 5000,
};

/// ATmega128 (Microchip DS2467, "Pin Configurations"): PF0..PF7 =
/// ADC0..ADC7.
const MEGA128: Family = Family {
    pads: &[
        ("PF0", 0),
        ("PF1", 1),
        ("PF2", 2),
        ("PF3", 3),
        ("PF4", 4),
        ("PF5", 5),
        ("PF6", 6),
        ("PF7", 7),
    ],
    ntc_pad: "PF0",
    diode_pad: "PF1",
    regs: CLASSIC_IO_ADC,
    refs_vcc: 0x40,
    supply_mv: 5000,
};

/// ATtiny13 (DS2535) and ATtiny25/45/85 (DS2586), "Pin Configurations":
/// ADC0 PB5, ADC1 PB2, ADC2 PB4, ADC3 PB3. REFS = 0 is Vcc on both ADMUX
/// layouts (REFS0 = 1 is the internal 1.1 V on the ATtiny13, AREF on the
/// ATtiny25/45/85).
const TINY_X5: Family = Family {
    pads: &[("PB2", 1), ("PB3", 3), ("PB4", 2), ("PB5", 0)],
    ntc_pad: "PB5",
    diode_pad: "PB2",
    regs: CLASSIC_IO_ADC,
    refs_vcc: 0x00,
    supply_mv: 5000,
};

/// ATtiny24/44/84 (DS8006, "Pin Configurations"): PA0..PA7 = ADC0..ADC7,
/// the same pads as the ATmega164 family. REFS = 00 is Vcc.
const TINY_X4: Family = Family {
    pads: MEGA_X4.pads,
    ntc_pad: "PA0",
    diode_pad: "PA1",
    regs: CLASSIC_IO_ADC,
    refs_vcc: 0x00,
    supply_mv: 5000,
};

/// ATmega169P (DS8018, "Pin Configurations"): PF0..PF7 = ADC0..ADC7, on
/// the 328P-layout extended I/O registers.
const MEGA169: Family = Family {
    pads: MEGA128.pads,
    ntc_pad: "PF0",
    diode_pad: "PF1",
    regs: EXTENDED_IO_ADC,
    refs_vcc: 0x40,
    supply_mv: 5000,
};

/// ATtiny1634 (Atmel-8303H Table 19-4): ADC0..ADC4 = PA3..PA7, ADC5..ADC8 =
/// PB0..PB3, ADC9..ADC11 = PC0..PC2. REFS = 00 is Vcc.
const TINY1634: Family = Family {
    pads: &[
        ("PA3", 0),
        ("PA4", 1),
        ("PA5", 2),
        ("PA6", 3),
        ("PA7", 4),
        ("PB0", 5),
        ("PB1", 6),
        ("PB2", 7),
        ("PB3", 8),
        ("PC0", 9),
        ("PC1", 10),
        ("PC2", 11),
    ],
    ntc_pad: "PA3",
    diode_pad: "PA4",
    regs: TINY1634_ADC,
    refs_vcc: 0x00,
    supply_mv: 5000,
};

/// ATmega128RFA1/RFR2 (Atmel-8266F, "Pin Configurations"): PF0..PF7 =
/// ADC0..ADC7 on the 328P-layout registers. REFS = 01 is AVDD, the 1.8 V
/// internal regulator (Table 27-10), so the decks run from a 1.8 V rail.
const MEGA_RF: Family = Family {
    pads: MEGA128.pads,
    ntc_pad: "PF0",
    diode_pad: "PF1",
    regs: EXTENDED_IO_ADC,
    refs_vcc: 0x40,
    supply_mv: 1800,
};

/// ATmega16M1/64M1 (Atmel-8209F Table 22-5 and "Pin Descriptions"): ADC0 =
/// PE2, ADC1..3 = PD4..PD6, ADC4 = PB7, ADC5 = PB2, ADC6 = PB5, ADC7 = PB6,
/// ADC8..10 = PC4..PC6. REFS = 01 is AVcc.
const MEGA_M1: Family = Family {
    pads: &[
        ("PB2", 5),
        ("PB5", 6),
        ("PB6", 7),
        ("PB7", 4),
        ("PC4", 8),
        ("PC5", 9),
        ("PC6", 10),
        ("PD4", 1),
        ("PD5", 2),
        ("PD6", 3),
        ("PE2", 0),
    ],
    ntc_pad: "PE2",
    diode_pad: "PD4",
    regs: EXTENDED_IO_ADC,
    refs_vcc: 0x40,
    supply_mv: 5000,
};

fn signal_path(pad: &str) -> String {
    format!("board.analog.{}_volts", pad.to_ascii_lowercase())
}

/// Beta-parameter NTC resistance, the model card in the fixture.
fn ntc_resistance_ohms(temperature_c: f64) -> f64 {
    10_000.0 * (3950.0 * (1.0 / (temperature_c + 273.15) - 1.0 / 298.15)).exp()
}

/// Independent Shockley load line at `supply_v`, including the diode's
/// series resistance.
pub(super) fn diode_load_line_voltage(supply_v: f64) -> f64 {
    const LIMIT_OHMS: f64 = 1_000.0;
    const DIODE_IS_A: f64 = 2.52e-9;
    const DIODE_N: f64 = 1.752;
    const DIODE_RS_OHMS: f64 = 0.568;
    const THERMAL_V: f64 = 1.380_649e-23 * 300.0 / 1.602_176_634e-19;
    let current_at_junction_voltage =
        |junction_v: f64| DIODE_IS_A * ((junction_v / (DIODE_N * THERMAL_V)).exp() - 1.0);
    let residual = |junction_v: f64| {
        let current = current_at_junction_voltage(junction_v);
        (supply_v - junction_v - current * DIODE_RS_OHMS) / LIMIT_OHMS - current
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
/// `u16` millivolts by rounding, then `cpu/avr.rs` scales by 1024/reference
/// with an integer divide. Replicate that order so a mismatch is real
/// physics, not rounding.
fn expected_adc_count(voltage_v: f64, reference_mv: u32) -> u16 {
    let millivolts = (voltage_v * 1000.0).round() as u32;
    (millivolts * 1024 / reference_mv).min(1023) as u16
}

/// `LDI R16,<ADMUX> ; STS ADMUX,R16 ; LDI R17,0xC0 ; STS ADCSRA,R17 ;
/// poll ADSC ; LDS R18,ADCL ; LDS R19,ADCH ; RJMP .` — the analogRead sequence, with the
/// result already in the register pair firmware would use.
fn convert_and_read_program(regs: &AdcRegs, admux: u8) -> [u16; 15] {
    [
        0xE000 | (u16::from(admux & 0xF0) << 4) | u16::from(admux & 0x0F), // LDI R16, ADMUX
        0x9300,                                                            // STS (R16), k
        regs.admux,
        0xEC10, // LDI R17, 0xC0 (ADEN|ADSC)
        0x9310, // STS (R17), k
        regs.adcsra,
        0x9140, // LDS R20, ADCSRA
        regs.adcsra,
        0xFD46, // SBRC R20, ADSC
        0xCFFC, // RJMP back to LDS R20
        0x9120, // LDS R18, k
        regs.adcl,
        0x9130, // LDS R19, k
        regs.adch,
        0xCFFF, // RJMP .
    ]
}

struct Bench {
    machine: Machine<Avr>,
    session: CosimSession,
    regs: &'static AdcRegs,
    refs_vcc: u8,
}

impl Bench {
    /// Load one board profile, overlay the generic decks and run the NTC and
    /// diode circuits once per temperature. `first_io` names the profile's
    /// own first `board_io` entry, so the overload cannot silently drop it.
    fn new(system: &str, first_io: Option<&str>, family: &'static Family) -> Self {
        let system_path = root(system);
        let mut profile = SystemManifest::from_file(&system_path).expect("load AVR profile");
        assert!(
            profile.external_devices.is_empty(),
            "the generic decks are the only stimulus"
        );
        assert_eq!(
            profile.board_io.first().map(|io| io.id.as_str()),
            first_io,
            "{system} keeps its own board_io bindings"
        );

        let analog =
            SystemManifest::from_file(root("examples/arduino-uno-io/analog-ntc-diode-system.yaml"))
                .expect("load generic NTC divider and diode netlists");
        profile.cosim_models = analog.cosim_models;
        let supply = format!("{}", f64::from(family.supply_mv) / 1000.0);
        for model in &mut profile.cosim_models {
            // Run the deck from the family's analog rail.
            let netlist = model.config["netlist_text"].as_str().unwrap();
            assert_eq!(netlist.matches(" dc 5.0").count(), 1, "{} rail", model.id);
            let netlist = netlist.replace(" dc 5.0", &format!(" dc {supply}"));
            model
                .config
                .insert("netlist_text".into(), netlist.as_str().into());
            model
                .config
                .insert("vdd".into(), (f64::from(family.supply_mv) / 1000.0).into());
            let (probe, pad) = match model.id.as_str() {
                "ntc_divider" => ("v_sense", family.ntc_pad),
                "diode_load_line" => ("v_diode", family.diode_pad),
                other => panic!("unexpected deck model {other}"),
            };
            let previous = model.outputs.insert(probe.to_string(), signal_path(pad));
            assert!(previous.is_some(), "{} has no {probe} output", model.id);
        }

        let chip_path = system_path.parent().unwrap().join(&profile.chip);
        let chip = ChipDescriptor::from_file(&chip_path).expect("load ATmega descriptor");
        assert!(chip.analog_pin_conflicts().is_empty());
        let analog = chip.analog_pin_table();
        let pads: Vec<(&str, u8)> = analog
            .iter()
            .map(|(pad, pin)| {
                assert_eq!(pin.peripheral, "adc", "{system}: {pad} names the converter");
                (pad.as_str(), pin.channel)
            })
            .collect();
        assert_eq!(
            pads, family.pads,
            "{system}: the descriptor's map is the family's ADC pad map"
        );

        let bus = SystemBus::from_config(&chip, &profile).expect("build AVR bus");
        let mut cpu = Avr::for_chip_name(&chip.name);
        cpu.load_words(0, &convert_and_read_program(&family.regs, family.refs_vcc));
        let machine = Machine::new(cpu, bus);
        let session = CosimSession::new(&profile.cosim_models, Path::new("."), &machine.bus)
            .expect("build analog co-simulation")
            .expect("fixture carries both analog devices");
        assert_eq!(
            session.binding_errors(),
            &[] as &[RoutingError],
            "{system}: the generic netlists must resolve to ADC0/ADC1"
        );
        Self {
            machine,
            session,
            regs: &family.regs,
            refs_vcc: family.refs_vcc,
        }
    }

    /// One firmware conversion of `channel`: rewrite the program's ADMUX
    /// immediate and execute the register sequence from reset.
    fn convert(&mut self, channel: u8) -> (u16, u8) {
        self.machine.cpu.load_words(
            0,
            &convert_and_read_program(self.regs, self.refs_vcc | channel),
        );
        self.machine.cpu.pc = 0;
        // The timed ADC needs up to 26 ADC clocks at /2, including
        // prescaler alignment. Require firmware to finish both reads.
        for _ in 0..64 {
            self.machine.step().expect("execute one AVR instruction");
            if self.machine.cpu.pc == 28 {
                break;
            }
        }
        let cpu = &self.machine.cpu;
        assert_eq!(cpu.pc, 28, "ADC polling loop timed out");
        let code = u16::from(cpu.r[18]) | (u16::from(cpu.r[19]) << 8);
        (code, cpu.adcsra)
    }
}

#[test]
fn megaavr_ntc_and_diode_netlists_reach_adc0_adc1_end_to_end() {
    let mut covered = Vec::new();

    for (system, first_io, family) in [
        ("configs/systems/arduino-uno.yaml", "status_led", &MEGA_X8),
        ("configs/systems/arduino-nano.yaml", "status_led", &MEGA_X8),
        ("configs/systems/controllino-mini.yaml", "in0", &MEGA_X8),
        (SIMAVR_MEGA48, "status_led", &MEGA_X8),
        (SIMAVR_MEGA88, "status_led", &MEGA_X8),
        (SIMAVR_MEGA168, "status_led", &MEGA_X8),
        (SIMAVR_MEGA328, "status_led", &MEGA_X8),
        (SIMAVR_MEGA328PB, "status_led", &MEGA_X8),
        (SIMAVR_MEGA164, "status_led", &MEGA_X4),
        (SIMAVR_MEGA324, "status_led", &MEGA_X4),
        (SIMAVR_MEGA644, "status_led", &MEGA_X4),
        (SIMAVR_MEGA1284P, "status_led", &MEGA_X4),
        (SIMAVR_MEGA8, "status_led", &MEGA8),
        (SIMAVR_MEGA16, "status_led", &MEGA16_32),
        (SIMAVR_MEGA32, "status_led", &MEGA16_32),
        (SIMAVR_MEGA128, "status_led", &MEGA128),
        (SIMAVR_TINY13, "status_led", &TINY_X5),
        (SIMAVR_TINY25, "status_led", &TINY_X5),
        (SIMAVR_TINY45, "status_led", &TINY_X5),
        (SIMAVR_TINY85, "status_led", &TINY_X5),
        (SIMAVR_TINY24, "status_led", &TINY_X4),
        (SIMAVR_TINY44, "status_led", &TINY_X4),
        (SIMAVR_TINY84, "status_led", &TINY_X4),
        (SIMAVR_MEGA169P, "status_led", &MEGA169),
        (SIMAVR_TINY1634, "status_led", &TINY1634),
        (SIMAVR_MEGA16M1, "status_led", &MEGA_M1),
        (SIMAVR_MEGA64M1, "status_led", &MEGA_M1),
        (SIMAVR_MEGA128RFA1, "status_led", &MEGA_RF),
        (SIMAVR_MEGA128RFR2, "status_led", &MEGA_RF),
    ] {
        let mut bench = Bench::new(system, Some(first_io), family);
        let supply_v = f64::from(family.supply_mv) / 1000.0;
        let expected_diode_v = diode_load_line_voltage(supply_v);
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

            let ntc_v = signal_voltage(&bench.session, &signal_path(family.ntc_pad));
            let expected_ntc_v =
                supply_v * 10_000.0 / (ntc_resistance_ohms(temperature_c) + 10_000.0);
            assert!(
                (ntc_v - expected_ntc_v).abs() < 1e-9,
                "{system}: at {temperature_c} C the Beta divider should be \
                 {expected_ntc_v} V, got {ntc_v} V"
            );
            let diode_v = signal_voltage(&bench.session, &signal_path(family.diode_pad));
            assert!(
                (diode_v - expected_diode_v).abs() < 2e-5,
                "{system}: the Shockley diode load line should be {expected_diode_v} V, \
                 got {diode_v} V"
            );

            let (ntc_code, ntc_status) = bench.convert(0);
            assert_eq!(
                ntc_code,
                expected_adc_count(ntc_v, family.supply_mv),
                "{system}: firmware ADCL/ADCH on ADC0 must report the solved NTC voltage"
            );
            assert_ne!(
                ntc_status & (1 << 4),
                0,
                "ADIF sets when the conversion ends"
            );
            assert_eq!(
                ntc_status & (1 << 6),
                0,
                "ADSC clears when the conversion ends"
            );

            let (diode_code, _) = bench.convert(1);
            assert_eq!(
                diode_code,
                expected_adc_count(diode_v, family.supply_mv),
                "{system}: firmware ADCL/ADCH on ADC1 must report the solved diode voltage"
            );

            // ADC2 has no deck. The `avr_adc` model's documented undriven level
            // is 2500 mV: 512 against 5 V AVcc and full scale against the
            // 1.8 V AVDD, so the code proves the routed inputs did not bleed
            // sideways.
            let (floating, _) = bench.convert(2);
            assert_eq!(
                floating,
                expected_adc_count(2.5, family.supply_mv),
                "{system}: an unrouted ADC2 must keep the model's mid-rail default"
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
            "{system}: the 25 C NTC divider is exactly half scale of its supply"
        );
        covered.push(system);
    }

    assert_eq!(
        covered,
        [
            "configs/systems/arduino-uno.yaml",
            "configs/systems/arduino-nano.yaml",
            "configs/systems/controllino-mini.yaml",
            SIMAVR_MEGA48,
            SIMAVR_MEGA88,
            SIMAVR_MEGA168,
            SIMAVR_MEGA328,
            SIMAVR_MEGA328PB,
            SIMAVR_MEGA164,
            SIMAVR_MEGA324,
            SIMAVR_MEGA644,
            SIMAVR_MEGA1284P,
            SIMAVR_MEGA8,
            SIMAVR_MEGA16,
            SIMAVR_MEGA32,
            SIMAVR_MEGA128,
            SIMAVR_TINY13,
            SIMAVR_TINY25,
            SIMAVR_TINY45,
            SIMAVR_TINY85,
            SIMAVR_TINY24,
            SIMAVR_TINY44,
            SIMAVR_TINY84,
            SIMAVR_MEGA169P,
            SIMAVR_TINY1634,
            SIMAVR_MEGA16M1,
            SIMAVR_MEGA64M1,
            SIMAVR_MEGA128RFA1,
            SIMAVR_MEGA128RFR2,
        ],
        "every classic AVR profile on the shared converter runs the generic decks"
    );
}

#[test]
fn standalone_644p_and_168_route_package_pads_to_the_clocked_adc() {
    for (system, family) in [
        ("configs/systems/atmega644p.yaml", &MEGA_X4),
        ("configs/systems/atmega168.yaml", &MEGA_X8),
    ] {
        let mut bench = Bench::new(system, None, family);
        bench
            .session
            .set_signal_number("ui.ntc.temperature_c", 85.0)
            .unwrap();
        let boundary = bench.session.cycles_until_boundary(0);
        let (steps, errors) = bench
            .session
            .advance_to(boundary, &mut bench.machine.bus)
            .unwrap();
        assert_eq!(steps.len(), 2);
        assert!(errors.is_empty(), "{system}: {errors:?}");
        let divider = 5.0 * 10_000.0 / (ntc_resistance_ohms(85.0) + 10_000.0);
        for (channel, volts) in [(0, divider), (1, diode_load_line_voltage(5.0)), (2, 2.5)] {
            let (code, status) = bench.convert(channel);
            assert_eq!(
                code,
                expected_adc_count(volts, 5000),
                "{system} ADC{channel}"
            );
            assert_eq!(status & 0x50, 0x10, "ADIF set and ADSC clear");
        }
    }
}
