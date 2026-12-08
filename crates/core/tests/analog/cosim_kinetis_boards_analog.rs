// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

//! The FRDM-K64F and FRDM-KW41Z profiles solve the generic NTC divider,
//! Shockley diode and plain divider through their chip descriptor's
//! `analog_pins:` map into the part's `kinetis_adc16` converters:
//!
//! | Profile                  | Chip descriptor             | Converters  |
//! | ------------------------ | --------------------------- | ----------- |
//! | `frdm-k64f`              | `mk64f12.yaml`              | ADC0, ADC1  |
//! | `onboarding/nxp-k6xf`    | `onboarding/nxp-k6xf.yaml`  | ADC0, ADC1  |
//! | `frdm-kw41z`             | `mkw41z4.yaml`              | ADC0        |
//! | `frdm-kw41z-lcd`         | `mkw41z4.yaml`              | ADC0        |
//! | `onboarding/s32k118`     | `onboarding/s32k118.yaml`   | ADC0 (S32K1 map) |
//!
//! The circuits are the Teensy 4.1 deck's three netlists, unchanged. Only the
//! pad each one names differs. On the K64F the diode sits on PTC11
//! (Arduino A4), which is ADC1_SE7b: the conversion only reads it with
//! CFG2.MUXSEL set, and ADCH 7 with MUXSEL clear reads the unrouted PTE3.
//!
//! This file transcribes the Zephyr hal_nxp pinctrl ADC signals of each
//! package, so a map with a missing, extra or swapped pad fails here. The
//! config crate's `chip_analog_pins` gate does not read
//! `configs/chips/onboarding/`.
//!
//! No firmware runs: the test writes ADC_CFG1/CFG2/SC1A and reads SC1A and
//! RA through the production `Machine` bus.

use super::cosim_teensy41_analog::{
    board_machine, diode_load_line_voltage, ntc_resistance_ohms, signal_voltage, DECK,
};
use crate::common::root;
use labwired_config::{ChipDescriptor, SystemManifest};
use labwired_core::cosim::{CosimSession, RoutingError};
use labwired_core::cpu::CortexM;
use labwired_core::{Bus, DebugControl, Machine};
use std::collections::BTreeMap;
use std::path::Path;

/// One converter input: (pad, converter base, ADCH, CFG2.MUXSEL).
#[derive(Clone, Copy)]
struct Input {
    pad: &'static str,
    base: u64,
    adch: u32,
    muxsel: bool,
}

/// Register offsets of one converter layout.
#[derive(Clone, Copy)]
struct Regs {
    sc1a: u64,
    cfg1: u64,
    cfg2: u64,
    ra: u64,
}

const ADC16_REGS: Regs = Regs {
    sc1a: 0x00,
    cfg1: 0x08,
    cfg2: 0x0c,
    ra: 0x10,
};

/// NXP `S32K118_ADC.h`: SC1[16], CFG1 0x40, CFG2 0x44, R[16] at 0x48.
const S32K1_REGS: Regs = Regs {
    sc1a: 0x00,
    cfg1: 0x40,
    cfg2: 0x44,
    ra: 0x48,
};

struct Family {
    profiles: &'static [&'static str],
    regs: &'static Regs,
    /// (pad, converter id, input) of every ADC pad on the package.
    pads: &'static [(&'static str, &'static str, u8)],
    ntc: Input,
    diode: Input,
    divider: Input,
    /// Unrouted, on the NTC's converter.
    idle: Input,
    /// A pad of the other family's map that this package does not publish.
    foreign_pad: &'static str,
}

const ADC0: u64 = 0x4003_B000;
const ADC1: u64 = 0x400B_B000;

const K64F: Family = Family {
    profiles: &[
        "configs/systems/frdm-k64f.yaml",
        "configs/systems/onboarding/nxp-k6xf.yaml",
    ],
    regs: &ADC16_REGS,
    pads: &[
        ("PTA17", "adc1", 17),
        ("PTB0", "adc0", 8),
        ("PTB1", "adc0", 9),
        ("PTB10", "adc1", 14),
        ("PTB11", "adc1", 15),
        ("PTB2", "adc0", 12),
        ("PTB3", "adc0", 13),
        ("PTC0", "adc0", 14),
        ("PTC1", "adc0", 15),
        ("PTC10", "adc1", 26),
        ("PTC11", "adc1", 27),
        ("PTC2", "adc0", 24),
        ("PTC8", "adc1", 24),
        ("PTC9", "adc1", 25),
        ("PTD1", "adc0", 25),
        ("PTD5", "adc0", 26),
        ("PTD6", "adc0", 27),
        ("PTE0", "adc1", 4),
        ("PTE1", "adc1", 5),
        ("PTE2", "adc1", 6),
        ("PTE24", "adc0", 17),
        ("PTE25", "adc0", 18),
        ("PTE3", "adc1", 7),
    ],
    ntc: Input {
        pad: "PTB2",
        base: ADC0,
        adch: 12,
        muxsel: false,
    },
    diode: Input {
        pad: "PTC11",
        base: ADC1,
        adch: 7,
        muxsel: true,
    },
    divider: Input {
        pad: "PTB10",
        base: ADC1,
        adch: 14,
        muxsel: false,
    },
    idle: Input {
        pad: "PTB3",
        base: ADC0,
        adch: 13,
        muxsel: false,
    },
    foreign_pad: "PTB18",
};

const KW41Z: Family = Family {
    profiles: &[
        "configs/systems/frdm-kw41z.yaml",
        "configs/systems/frdm-kw41z-lcd.yaml",
    ],
    regs: &ADC16_REGS,
    pads: &[
        ("PTA19", "adc0", 5),
        ("PTB1", "adc0", 1),
        ("PTB18", "adc0", 4),
        ("PTB2", "adc0", 3),
        ("PTB3", "adc0", 2),
    ],
    ntc: Input {
        pad: "PTB18",
        base: ADC0,
        adch: 4,
        muxsel: false,
    },
    diode: Input {
        pad: "PTB2",
        base: ADC0,
        adch: 3,
        muxsel: false,
    },
    divider: Input {
        pad: "PTB1",
        base: ADC0,
        adch: 1,
        muxsel: false,
    },
    idle: Input {
        pad: "PTB3",
        base: ADC0,
        adch: 2,
        muxsel: false,
    },
    foreign_pad: "PTB10",
};

const S32K118: Family = Family {
    profiles: &["configs/systems/onboarding/s32k118.yaml"],
    regs: &S32K1_REGS,
    pads: &[
        ("PTA0", "adc0", 0),
        ("PTA1", "adc0", 1),
        ("PTA6", "adc0", 2),
        ("PTA7", "adc0", 3),
        ("PTB0", "adc0", 4),
        ("PTB1", "adc0", 5),
        ("PTB2", "adc0", 6),
        ("PTB3", "adc0", 7),
        ("PTC0", "adc0", 8),
        ("PTC1", "adc0", 9),
        ("PTC14", "adc0", 12),
        ("PTC15", "adc0", 13),
        ("PTC16", "adc0", 14),
        ("PTC17", "adc0", 15),
        ("PTC2", "adc0", 10),
        ("PTC3", "adc0", 11),
    ],
    ntc: Input {
        pad: "PTA0",
        base: ADC0,
        adch: 0,
        muxsel: false,
    },
    diode: Input {
        pad: "PTC14",
        base: ADC0,
        adch: 12,
        muxsel: false,
    },
    divider: Input {
        pad: "PTB2",
        base: ADC0,
        adch: 6,
        muxsel: false,
    },
    idle: Input {
        pad: "PTB3",
        base: ADC0,
        adch: 7,
        muxsel: false,
    },
    foreign_pad: "PTB10",
};

const FAMILIES: [&Family; 3] = [&K64F, &KW41Z, &S32K118];

/// Parked `b .` guest in SRAM; both parts map 0x2000_0000 upward.
const SPIN_PC: u32 = 0x2000_0100;
const STACK_TOP: u32 = 0x2000_4000;

const SC1_COCO: u32 = 1 << 7;
/// CFG1.MODE = 1: 12-bit single-ended, bus clock, ADIV 1.
const CFG1_12_BIT: u32 = 1 << 2;
const CFG2_MUXSEL: u32 = 1 << 4;

fn signal_path(pad: &str) -> String {
    format!("board.analog.{}_volts", pad.to_ascii_lowercase())
}

/// floor(mV * 4096 / 3300), clamped: the 12-bit code on a 3.3 V VREFH. The
/// router hands the converter the solved level rounded to a millivolt.
fn expected_code(volts: f64) -> u32 {
    let millivolts = ((volts * 1000.0).round() as u32).min(3300);
    (millivolts * 4096 / 3300).min(4095)
}

/// Load one profile, overlay the Teensy deck's `cosim_models` with the three
/// probes moved to `family`'s pads (the divider to `divider_pad`), and build
/// the machine and co-simulation.
fn bench(
    system: &str,
    family: &Family,
    divider_pad: &str,
) -> (Machine<CortexM>, CosimSession, ChipDescriptor) {
    let system_path = root(system);
    let mut profile = SystemManifest::from_file(&system_path).expect("load the Kinetis profile");
    let deck = SystemManifest::from_file(root(DECK)).expect("load the generic analog deck");
    profile.cosim_models = deck.cosim_models;
    for model in &mut profile.cosim_models {
        let (probe, pad) = match model.id.as_str() {
            "ntc_divider" => ("v_sense", family.ntc.pad),
            "diode_load_line" => ("v_diode", family.diode.pad),
            "a12_divider" => ("v_a12", divider_pad),
            other => panic!("unexpected deck model {other}"),
        };
        let previous = model.outputs.insert(probe.to_string(), signal_path(pad));
        assert!(previous.is_some(), "{} has no {probe} output", model.id);
    }
    let chip_path = system_path.parent().unwrap().join(&profile.chip);
    let mut chip = ChipDescriptor::from_file(&chip_path).expect("load the Kinetis descriptor");
    // The onboarding descriptor's declarative banks name files relative to
    // its own directory, and only `configs/chips/*.yaml` paths are embedded.
    for peripheral in &mut chip.peripherals {
        if let Some(serde_yaml::Value::String(path)) = peripheral.config.get_mut("path") {
            if path.starts_with("../../") {
                *path = chip_path
                    .parent()
                    .unwrap()
                    .join(&*path)
                    .to_string_lossy()
                    .into_owned();
            }
        }
    }

    let machine = board_machine(&chip, &profile, SPIN_PC, STACK_TOP);
    let session = CosimSession::new(&profile.cosim_models, Path::new("."), &machine.bus)
        .expect("build analog co-simulation")
        .expect("fixture carries the analog devices");
    (machine, session, chip)
}

/// Convert `input` once and return RA, or None when COCO never rises.
/// On the S32K1 a CFG2 of 0 is SMPLTS 0 (one ADCK of sampling).
fn convert(machine: &mut Machine<CortexM>, family: &Family, input: Input) -> Option<u32> {
    let Regs {
        sc1a,
        cfg1,
        cfg2,
        ra,
    } = *family.regs;
    let (sc1a, ra) = (input.base + sc1a, input.base + ra);
    let cfg2_value = if input.muxsel { CFG2_MUXSEL } else { 0 };
    let bus = &mut machine.bus;
    bus.write_u32(input.base + cfg1, CFG1_12_BIT)
        .expect("write CFG1");
    bus.write_u32(input.base + cfg2, cfg2_value)
        .expect("write CFG2");
    bus.write_u32(sc1a, input.adch).expect("write SC1A");
    // 3 + 20 ADCK on the bus clock is 23 CPU cycles.
    for _ in 0..100 {
        if machine.bus.read_u32(sc1a).expect("read SC1A") & SC1_COCO != 0 {
            let code = machine.bus.read_u32(ra).expect("read RA");
            let status = machine.bus.read_u32(sc1a).expect("read SC1A");
            assert_eq!(status & SC1_COCO, 0, "the RA read clears COCO");
            return Some(code);
        }
        machine.run(Some(1)).expect("advance the guest one cycle");
    }
    None
}

#[test]
fn kinetis_analog_pins_are_the_package_adc_pads() {
    for family in FAMILIES {
        for system in family.profiles {
            let (_machine, _session, chip) = bench(system, family, family.divider.pad);
            let mapped: BTreeMap<&str, (&str, u8)> = chip
                .analog_pins
                .iter()
                .map(|(pad, pin)| (pad.as_str(), (pin.peripheral.as_str(), pin.channel)))
                .collect();
            let expected: BTreeMap<&str, (&str, u8)> = family
                .pads
                .iter()
                .map(|(pad, adc, input)| (*pad, (*adc, *input)))
                .collect();
            assert_eq!(mapped, expected, "{system}: analog_pins is the ADC pad set");
        }
    }
}

#[test]
fn kinetis_ntc_diode_divider_reach_the_adc_end_to_end() {
    for family in FAMILIES {
        for system in family.profiles {
            let (mut machine, mut session, _chip) = bench(system, family, family.divider.pad);
            assert_eq!(
                session.binding_errors(),
                &[] as &[RoutingError],
                "{system}: the netlists must resolve through the probe pads"
            );
            let expected_diode_v = diode_load_line_voltage();
            let expected_divider_v = 3.3 * 4_700.0 / (10_000.0 + 4_700.0);
            let mut samples = Vec::new();
            let mut cycles = 0;

            for temperature_c in [-20.0_f64, 25.0, 85.0] {
                session
                    .set_signal_number("ui.ntc.temperature_c", temperature_c)
                    .expect("set generic NTC temperature");
                cycles += session.cycles_until_boundary(cycles);
                let (steps, errors) = session
                    .advance_to(cycles, &mut machine.bus)
                    .expect("solve and route all three analog netlists");
                assert_eq!(steps.len(), 3, "{system}: all three netlists step");
                assert!(errors.is_empty(), "{system}: route errors: {errors:?}");

                let ntc_v = signal_voltage(&session, &signal_path(family.ntc.pad));
                let expected_ntc_v =
                    3.3 * 10_000.0 / (ntc_resistance_ohms(temperature_c) + 10_000.0);
                assert!(
                    (ntc_v - expected_ntc_v).abs() < 1e-9,
                    "{system}: at {temperature_c} C the Beta divider should be {expected_ntc_v} V, got {ntc_v} V"
                );
                let diode_v = signal_voltage(&session, &signal_path(family.diode.pad));
                assert!(
                    (diode_v - expected_diode_v).abs() < 2e-5,
                    "{system}: the Shockley load line should be {expected_diode_v} V, got {diode_v} V"
                );
                let divider_v = signal_voltage(&session, &signal_path(family.divider.pad));
                assert!(
                    (divider_v - expected_divider_v).abs() < 1e-9,
                    "{system}: the divider should be {expected_divider_v} V, got {divider_v} V"
                );

                let ntc_code = convert(&mut machine, family, family.ntc).expect("NTC conversion");
                assert_eq!(
                    ntc_code,
                    expected_code(ntc_v),
                    "{system}: RA ({}) reports the solved NTC voltage",
                    family.ntc.pad
                );
                assert_eq!(
                    convert(&mut machine, family, family.diode),
                    Some(expected_code(diode_v)),
                    "{system}: RA ({}) reports the solved diode voltage",
                    family.diode.pad
                );
                assert_eq!(
                    convert(&mut machine, family, family.divider),
                    Some(expected_code(divider_v)),
                    "{system}: RA ({}) reports the solved divider voltage",
                    family.divider.pad
                );
                assert_eq!(
                    convert(&mut machine, family, family.idle),
                    Some(0),
                    "{system}: {} is unrouted and keeps the 0 mV default",
                    family.idle.pad
                );
                if family.diode.muxsel {
                    let a_side = Input {
                        muxsel: false,
                        ..family.diode
                    };
                    assert_eq!(
                        convert(&mut machine, family, a_side),
                        Some(0),
                        "{system}: ADCH {} with MUXSEL clear is the unrouted a pad",
                        a_side.adch
                    );
                }
                samples.push((ntc_v, ntc_code));
            }

            assert!(
                samples[2].1 > samples[1].1 && samples[1].1 > samples[0].1,
                "{system}: ADC codes track the NTC temperature: {samples:?}"
            );
            assert_eq!(
                samples[1].1, 2048,
                "{system}: the 25 C NTC divider is half scale on the 3.3 V VREFH"
            );
        }
    }
}

/// A pad only the other family's package bonds to an ADC must be refused,
/// not aliased onto another input.
#[test]
fn kinetis_foreign_pad_is_refused() {
    for family in FAMILIES {
        for system in family.profiles {
            let pad = family.foreign_pad;
            let (_machine, session, chip) = bench(system, family, pad);
            assert!(
                !chip.analog_pin_table().contains_key(pad),
                "{system}: {pad} must not be published as an ADC input"
            );
            assert_eq!(
                session.binding_errors(),
                &[RoutingError::NoAdcChannel {
                    path: signal_path(pad),
                    pad: pad.to_ascii_lowercase(),
                }],
                "{system}: {pad} has no ADC function on this package"
            );
        }
    }
}
