// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

//! Eight more STM32 boards solve the generic NTC divider and Shockley diode
//! load line through their chip descriptor's `analog_pins:` map:
//!
//! | Profile           | Chip        | Converter        | PA0 / PA1     |
//! | ----------------- | ----------- | ---------------- | ------------- |
//! | `nucleo-h723zg`   | STM32H723ZG | H7, 16-bit `DR`  | INP16 / INP17 |
//! | `nucleo-h753zi`   | STM32H753ZI | H7, 16-bit `DR`  | INP16 / INP17 |
//! | `nucleo_h753zi`   | STM32H753ZI | H7, 16-bit `DR`  | INP16 / INP17 |
//! | `stm32h735-smoke` | STM32H735VG | H7, 16-bit `DR`  | INP16 / INP17 |
//! | `nucleo-u545re`   | STM32U545RE | U5, 14-bit `DR`  | IN5 / IN6     |
//! | `nucleo-h563zi-demo` | STM32H563ZI | H5, 12-bit `DR` | INP0 / INP1 |
//! | `nucleo-h533re`   | STM32H533RE | H5, 12-bit `DR`  | INP0 / INP1   |
//! | `nucleo-h533re-bme280` | STM32H533RE | H5, 12-bit `DR` | INP0 / INP1 |
//!
//! The decks are byte-identical circuits to the NUCLEO-L476RG deck and name
//! only `board.analog.pa0_volts` / `board.analog.pa1_volts`. Each descriptor
//! map is compared against the ST STM32_open_pin_data table transcribed here,
//! so a map copied from another family or another package fails.
//!
//! Three facts are new on these boards:
//!
//! * The count is checked at the converter's own width. The 1650 mV NTC
//!   midpoint is 32752 on the H7 and 8188 on the U5; a 12-bit 2047 would mean
//!   the route landed on the wrong code path.
//! * The LQFP144 H7 parts map PF13 and PF14 to ADC2, the only converter those
//!   pads reach. The reroute test reads the diode on ADC2 and proves ADC1
//!   channel 2 does not see it: the router keys on the converter, not only on
//!   the channel number.
//! * The 100-pin H735 bonds no port F pad and the U545 "Q" package gives up
//!   PC4. Those pads are refused, although a larger package of the same die
//!   carries them. The H563 descriptor models ADC1 only, so PF13 (ADC2 only)
//!   is refused there. The LQFP64 H533 bonds no port F pad, so PF11 is
//!   refused there; its PC0-PC5 inputs wait for a GPIOC declaration.
//! * The H563 reroute reads PA5 on INP19. The H5 converter shares the L4
//!   register file, whose IN0..IN18 range would refuse that channel.
//!
//! The H7 sequence follows the bring-up order of RM0433/RM0468 (leave deep
//! power-down, regulator, calibration, `ADEN`, `PCSEL`, `SQR1`, `ADSTART`).
//! It skips the ADC clock source selection and the regulator delay. The model
//! gates on the clock, `DEEPPWD`, `ADVREGEN` and `SQR1`; it stores `PCSEL` and
//! the calibration command without acting on them, so those two writes follow
//! the manual but a wrong value there would not fail this test. The U5 and H5
//! sequence is the shorter one `cosim_stm32l4u5_pin_functions_analog.rs` uses.
//! The H5 converter has the L4 register map (`CFGR.RES` resets to 12 bits).

use crate::common;
use common::root;
use labwired_config::{ChipDescriptor, SystemManifest};
use labwired_core::bus::SystemBus;
use labwired_core::cosim::{CosimSession, CosimSignalValue, RoutingError};
use labwired_core::cpu::CortexM;
use labwired_core::system::cortex_m::configure_cortex_m;
use labwired_core::{Bus, DebugControl, Machine};
use std::path::Path;

const ADC_ISR: u64 = 0x00;
const ADC_CR: u64 = 0x08;
const ADC_CFGR: u64 = 0x0C;
const ADC_PCSEL: u64 = 0x1C;
const ADC_SQR1: u64 = 0x30;
const ADC_DR: u64 = 0x40;

const ISR_ADRDY: u32 = 1 << 0;
const ISR_EOC: u32 = 1 << 2;
/// H7 `ISR.LDORDY` (bit 12): the regulator is up.
const ISR_LDORDY: u32 = 1 << 12;
const CR_ADEN: u32 = 1 << 0;
const CR_ADSTART: u32 = 1 << 2;
const CR_ADVREGEN: u32 = 1 << 28;
/// `CR.DEEPPWD` (bit 29) resets set on both layouts.
const CR_DEEPPWD: u32 = 1 << 29;
const CR_ADCAL: u32 = 1 << 31;
/// H7 `CFGR.JQDIS` (bit 31) resets set; `RES = 0b000` is the 16-bit width.
const CFGR_JQDIS: u32 = 1 << 31;

const VREF_MV: f64 = 3_300.0;
const SUPPLY_V: f64 = 3.3;

#[derive(Clone, Copy, Debug)]
enum Layout {
    /// RM0433/RM0468: `RCC_AHB1ENR` (+0xD8) bit 5 gates ADC1 and ADC2.
    H7,
    /// RM0456: `RCC_AHB2ENR1` (+0x8C) bit 10 gates ADC1.
    U5,
    /// RM0481: `RCC_AHB2ENR` (+0x8C) bit 10 gates ADC1 and ADC2.
    H5,
}

impl Layout {
    fn clock_gate(self) -> (u64, u32) {
        match self {
            Layout::H7 => (0xD8, 1 << 5),
            Layout::U5 | Layout::H5 => (0x8C, 1 << 10),
        }
    }

    /// Width of `DR` at the reset value of `CFGR.RES`.
    fn bits(self) -> u32 {
        match self {
            Layout::H7 => 16,
            Layout::U5 => 14,
            Layout::H5 => 12,
        }
    }
}

/// One `analog_pins:` entry: pad, converter, channel.
type Pad = (&'static str, &'static str, u8);

struct Board {
    profile: &'static str,
    system: &'static str,
    deck: &'static str,
    layout: Layout,
    /// The descriptor's full `analog_pins:` map (ST STM32_open_pin_data).
    pads: &'static [Pad],
    /// An ADC pad the generic deck does not use, for the reroute case.
    other_pad: Pad,
    /// A pad with no input on an instantiated converter in this package.
    refused_pad: &'static str,
}

/// ADC1 single-ended inputs every STM32H72x/H73x/H75x package here bonds
/// (`STM32H723ZGTx.xml`, `STM32H753ZITx.xml`, `STM32H735VGTx.xml`).
const H7_COMMON_PADS: [Pad; 14] = [
    ("PA0", "adc1", 16),
    ("PA1", "adc1", 17),
    ("PA2", "adc1", 14),
    ("PA3", "adc1", 15),
    ("PA4", "adc1", 18),
    ("PA5", "adc1", 19),
    ("PA6", "adc1", 3),
    ("PA7", "adc1", 7),
    ("PB0", "adc1", 9),
    ("PB1", "adc1", 5),
    ("PC0", "adc1", 10),
    ("PC1", "adc1", 11),
    ("PC4", "adc1", 4),
    ("PC5", "adc1", 8),
];

/// LQFP144 adds port F: PF11/PF12 on ADC1, PF13/PF14 on ADC2 only.
const H7_LQFP144_PADS: &[Pad] = &[
    H7_COMMON_PADS[0],
    H7_COMMON_PADS[1],
    H7_COMMON_PADS[2],
    H7_COMMON_PADS[3],
    H7_COMMON_PADS[4],
    H7_COMMON_PADS[5],
    H7_COMMON_PADS[6],
    H7_COMMON_PADS[7],
    H7_COMMON_PADS[8],
    H7_COMMON_PADS[9],
    H7_COMMON_PADS[10],
    H7_COMMON_PADS[11],
    H7_COMMON_PADS[12],
    H7_COMMON_PADS[13],
    ("PF11", "adc1", 2),
    ("PF12", "adc1", 6),
    ("PF13", "adc2", 2),
    ("PF14", "adc2", 6),
];

/// ADC1 inputs of the LQFP64 STM32H533RE (`STM32H533RETx.xml`) on its
/// declared GPIO ports A and B. PC0-PC5 wait for a GPIOC declaration.
const H533_LQFP64_PADS: &[Pad] = &[
    ("PA0", "adc1", 0),
    ("PA1", "adc1", 1),
    ("PA2", "adc1", 14),
    ("PA3", "adc1", 15),
    ("PA4", "adc1", 18),
    ("PA5", "adc1", 19),
    ("PA6", "adc1", 3),
    ("PA7", "adc1", 7),
    ("PB0", "adc1", 9),
    ("PB1", "adc1", 5),
];

const BOARDS: &[Board] = &[
    Board {
        profile: "nucleo-h723zg",
        system: "configs/systems/nucleo-h723zg.yaml",
        deck: "examples/nucleo-h723zg/analog-ntc-diode-pa0-pa1-system.yaml",
        layout: Layout::H7,
        pads: H7_LQFP144_PADS,
        other_pad: ("PF13", "adc2", 2),
        // PF3 is ADC3_INP5 only; the descriptor instantiates no ADC3.
        refused_pad: "PF3",
    },
    // Same LQFP144 ADC pad set; the deck names no part, so it loads unchanged.
    Board {
        profile: "nucleo-h753zi",
        system: "configs/systems/nucleo-h753zi.yaml",
        deck: "examples/nucleo-h723zg/analog-ntc-diode-pa0-pa1-system.yaml",
        layout: Layout::H7,
        pads: H7_LQFP144_PADS,
        other_pad: ("PF14", "adc2", 6),
        refused_pad: "PF3",
    },
    // The Renode-imported onboarding descriptor of the same part: it declares
    // only ports B and D, so the map alone publishes the ADC pads.
    Board {
        profile: "nucleo_h753zi",
        system: "configs/systems/onboarding/nucleo_h753zi.yaml",
        deck: "examples/nucleo-h723zg/analog-ntc-diode-pa0-pa1-system.yaml",
        layout: Layout::H7,
        pads: H7_LQFP144_PADS,
        other_pad: ("PF13", "adc2", 2),
        // PC2_C is ADC3_INP0 only; the descriptor instantiates no ADC3.
        refused_pad: "PC2",
    },
    Board {
        profile: "stm32h735-smoke",
        system: "configs/systems/stm32h735-smoke.yaml",
        deck: "examples/stm32h735-smoke/analog-ntc-diode-pa0-pa1-system.yaml",
        layout: Layout::H7,
        pads: &H7_COMMON_PADS,
        other_pad: ("PC5", "adc1", 8),
        // PF11 is ADC1_INP2 on LQFP144; the 100-pin package has no port F pad.
        refused_pad: "PF11",
    },
    Board {
        profile: "nucleo-u545re",
        system: "configs/systems/nucleo-u545re.yaml",
        deck: "examples/nucleo-u545re/analog-ntc-diode-pa0-pa1-system.yaml",
        layout: Layout::U5,
        // `STM32U545RETxQ.xml`.
        pads: &[
            ("PC0", "adc1", 1),
            ("PC1", "adc1", 2),
            ("PC2", "adc1", 3),
            ("PC3", "adc1", 4),
            ("PA0", "adc1", 5),
            ("PA1", "adc1", 6),
            ("PA2", "adc1", 7),
            ("PA3", "adc1", 8),
            ("PA4", "adc1", 9),
            ("PA5", "adc1", 10),
            ("PA6", "adc1", 11),
            ("PA7", "adc1", 12),
            ("PB0", "adc1", 15),
            ("PB1", "adc1", 16),
            ("PB2", "adc1", 17),
        ],
        other_pad: ("PB2", "adc1", 17),
        // PC4 is ADC1_IN13 on the non-Q package; the SMPS package gives it up.
        refused_pad: "PC4",
    },
    // The deck names no part, so the H723 deck loads unchanged.
    Board {
        profile: "nucleo-h563zi-demo",
        system: "configs/systems/nucleo-h563zi-demo.yaml",
        deck: "examples/nucleo-h723zg/analog-ntc-diode-pa0-pa1-system.yaml",
        layout: Layout::H5,
        // `STM32H563ZITx.xml`.
        pads: &[
            ("PA0", "adc1", 0),
            ("PA1", "adc1", 1),
            ("PA2", "adc1", 14),
            ("PA3", "adc1", 15),
            ("PA4", "adc1", 18),
            ("PA5", "adc1", 19),
            ("PA6", "adc1", 3),
            ("PA7", "adc1", 7),
            ("PB0", "adc1", 9),
            ("PB1", "adc1", 5),
            ("PC0", "adc1", 10),
            ("PC1", "adc1", 11),
            ("PC2", "adc1", 12),
            ("PC3", "adc1", 13),
            ("PC4", "adc1", 4),
            ("PC5", "adc1", 8),
            ("PF11", "adc1", 2),
            ("PF12", "adc1", 6),
        ],
        // INP19 is one channel past the L4 range: the H5 converter must take it.
        other_pad: ("PA5", "adc1", 19),
        // PF13 is ADC2_INP2 only; the descriptor models ADC1 only.
        refused_pad: "PF13",
    },
    Board {
        profile: "nucleo-h533re",
        system: "configs/systems/nucleo-h533re.yaml",
        deck: "examples/nucleo-h723zg/analog-ntc-diode-pa0-pa1-system.yaml",
        layout: Layout::H5,
        pads: H533_LQFP64_PADS,
        other_pad: ("PB0", "adc1", 9),
        // PF11 is ADC1_INP2 on LQFP144; the LQFP64 package has no port F pad.
        refused_pad: "PF11",
    },
    // Same chip descriptor; the BME280 profile's own deck is replaced.
    Board {
        profile: "nucleo-h533re-bme280",
        system: "configs/systems/nucleo-h533re-bme280.yaml",
        deck: "examples/nucleo-h723zg/analog-ntc-diode-pa0-pa1-system.yaml",
        layout: Layout::H5,
        pads: H533_LQFP64_PADS,
        other_pad: ("PA5", "adc1", 19),
        // The package bonds PC0 (INP10), but the descriptor declares no GPIOC.
        refused_pad: "PC0",
    },
];

/// Beta-parameter NTC resistance, the model card in every deck.
fn ntc_resistance_ohms(temperature_c: f64) -> f64 {
    10_000.0 * (3950.0 * (1.0 / (temperature_c + 273.15) - 1.0 / 298.15)).exp()
}

/// Independent Shockley load line at the 3.3 V rail, including the diode's
/// series resistance.
fn diode_load_line_voltage() -> f64 {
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

fn signal_voltage(session: &CosimSession, pad: &str) -> f64 {
    let path = format!("board.analog.{}_volts", pad.to_ascii_lowercase());
    match session.signals().get(&path) {
        Some(CosimSignalValue::F64(volts)) => *volts,
        other => panic!("expected solved voltage at {path}, got {other:?}"),
    }
}

/// Wrap the board bus in the production `Machine`, parked on a branch-to-self
/// guest, so a conversion completes through the same boundary firmware uses.
fn board_machine(mut bus: SystemBus) -> Machine<CortexM> {
    let spin_pc = 0x0800_0040;
    bus.write_u16(spin_pc, 0xe7fe).expect("write b ."); // b .
    let (mut cpu, _) = configure_cortex_m(&mut bus);
    cpu.pc = spin_pc as u32;
    cpu.sp = 0x2000_5000;
    let mut machine = Machine::new(cpu, bus);
    machine.config.peripheral_tick_interval = 1;
    machine.bus.config.peripheral_tick_interval = 1;
    machine
}

fn peripheral_base(chip: &ChipDescriptor, id: &str) -> u64 {
    chip.peripherals
        .iter()
        .find(|p| p.id == id)
        .unwrap_or_else(|| panic!("the descriptor must declare {id}"))
        .base_address
}

/// The count the model reports: the routed level becomes a 12-bit reference
/// count in whole millivolts and is widened to the converter's width.
fn expected_adc_count(voltage_v: f64, bits: u32) -> u32 {
    let millivolts = (voltage_v * 1000.0).round();
    let count12 = (millivolts * 4095.0 / VREF_MV).floor().clamp(0.0, 4095.0) as u32;
    count12 << (bits - 12)
}

/// Open the ADC clock gate and return the `CR` value of `adc` behind it.
fn clocked_cr(
    machine: &mut Machine<CortexM>,
    chip: &ChipDescriptor,
    board: &Board,
    adc: &str,
) -> u32 {
    let (offset, bit) = board.layout.clock_gate();
    let enr = peripheral_base(chip, "rcc") + offset;
    let bus = &mut machine.bus;
    let current = bus.read_u32(enr).expect("read the RCC gate");
    bus.write_u32(enr, current | bit)
        .expect("enable the ADC clock");
    bus.read_u32(peripheral_base(chip, adc) + ADC_CR)
        .expect("read CR")
}

/// One software-triggered regular conversion of `channel` on converter `adc`.
/// Every `CR` write is a read-modify-write: `CR` mixes command bits with the
/// latched regulator state, and a bare command word would drop `ADVREGEN`.
fn convert(
    board: &Board,
    chip: &ChipDescriptor,
    machine: &mut Machine<CortexM>,
    adc: &str,
    channel: u8,
) -> u32 {
    let name = board.profile;
    let base = peripheral_base(chip, adc);
    let cr = clocked_cr(machine, chip, board, adc);
    {
        let bus = &mut machine.bus;
        bus.write_u32(base + ADC_CR, (cr & !CR_DEEPPWD) | CR_ADVREGEN)
            .expect("leave deep power-down and start the regulator");
        if let Layout::H7 = board.layout {
            assert_ne!(
                bus.read_u32(base + ADC_ISR).expect("read ISR") & ISR_LDORDY,
                0,
                "{name}: the regulator must report LDORDY before a calibration"
            );
            let cr = bus.read_u32(base + ADC_CR).expect("read CR");
            bus.write_u32(base + ADC_CR, cr | CR_ADCAL)
                .expect("calibrate");
        }
        let cr = bus.read_u32(base + ADC_CR).expect("read CR");
        bus.write_u32(base + ADC_CR, cr | CR_ADEN).expect("enable");
        if let Layout::H7 = board.layout {
            bus.write_u32(base + ADC_CFGR, CFGR_JQDIS)
                .expect("select the 16-bit width");
            bus.write_u32(base + ADC_PCSEL, 1 << channel)
                .expect("preselect the channel");
        }
        bus.write_u32(base + ADC_SQR1, u32::from(channel) << 6)
            .expect("select SQ1");
        let cr = bus.read_u32(base + ADC_CR).expect("read CR");
        bus.write_u32(base + ADC_CR, cr | CR_ADSTART)
            .expect("start one regular conversion");
    }
    for _ in 0..40 {
        machine.run(Some(1)).expect("advance the guest one cycle");
    }
    let bus = &mut machine.bus;
    let status = bus.read_u32(base + ADC_ISR).expect("read ADC ISR");
    assert_ne!(status & ISR_ADRDY, 0, "{name}: {adc} ADRDY must be set");
    assert_ne!(status & ISR_EOC, 0, "{name}: {adc} EOC must follow ADSTART");
    bus.read_u32(base + ADC_DR).expect("read ADC DR")
}

/// Load the board profile, replace its co-simulation with the example deck
/// (optionally moving the diode probe to `diode_pad`), and bind it to the bus.
fn bench(
    board: &Board,
    diode_pad: Option<&str>,
) -> (ChipDescriptor, Machine<CortexM>, CosimSession) {
    let name = board.profile;
    let system_path = root(board.system);
    let mut profile = SystemManifest::from_file(&system_path)
        .unwrap_or_else(|error| panic!("load {name} profile: {error}"));
    assert_eq!(profile.name, name);
    let mut models = SystemManifest::from_file(root(board.deck))
        .unwrap_or_else(|error| panic!("load {}: {error}", board.deck))
        .cosim_models;
    if let Some(pad) = diode_pad {
        models[1].outputs.insert(
            "v_diode".to_string(),
            format!("board.analog.{}_volts", pad.to_ascii_lowercase()),
        );
    }
    profile.cosim_models = models;

    let chip_path = system_path.parent().unwrap().join(&profile.chip);
    let chip = ChipDescriptor::from_file(&chip_path)
        .unwrap_or_else(|error| panic!("load {name} descriptor: {error}"));
    let bus = SystemBus::from_config(&chip, &profile)
        .unwrap_or_else(|error| panic!("build the {name} bus: {error}"));
    let machine = board_machine(bus);
    let session = CosimSession::new(&profile.cosim_models, Path::new("."), &machine.bus)
        .unwrap_or_else(|error| panic!("build {name} co-simulation: {error}"))
        .unwrap_or_else(|| panic!("{name} deck carries its analog devices"));
    (chip, machine, session)
}

#[test]
fn h7_u545_and_h5_boards_solve_generic_decks_and_convert_at_native_width() {
    let expected_diode_v = diode_load_line_voltage();
    for board in BOARDS {
        let name = board.profile;
        let bits = board.layout.bits();
        let (chip, mut machine, mut session) = bench(board, None);

        assert_eq!(
            chip.analog_pin_conflicts(),
            Vec::new(),
            "{name}: the pin table and the analog pad map must agree"
        );
        assert_eq!(
            chip.analog_pins.len(),
            board.pads.len(),
            "{name}: the map publishes exactly the package ADC inputs"
        );
        for (pad, adc, channel) in board.pads {
            let pin = &chip.analog_pins[*pad];
            assert_eq!(
                (pin.peripheral.as_str(), pin.channel),
                (*adc, *channel),
                "{name}: {pad} must be {adc} channel {channel}"
            );
        }
        assert_eq!(
            session.binding_errors(),
            &[] as &[RoutingError],
            "{name}: PA0/PA1 must resolve through the chip pad map"
        );
        let channel_of = |pad: &str| chip.analog_pins[pad].channel;
        let (ntc_channel, diode_channel) = (channel_of("PA0"), channel_of("PA1"));

        assert_ne!(
            clocked_cr(&mut machine, &chip, board, "adc1") & CR_DEEPPWD,
            0,
            "{name}: the converter resets in deep power-down"
        );

        let mut cycles = 0;
        let mut samples = Vec::new();
        for temperature_c in [-20.0_f64, 25.0, 85.0] {
            session
                .set_signal_number("ui.ntc.temperature_c", temperature_c)
                .unwrap_or_else(|error| panic!("set {name} NTC temperature: {error}"));
            cycles += session.cycles_until_boundary(cycles);
            let (steps, errors) = session
                .advance_to(cycles, &mut machine.bus)
                .unwrap_or_else(|error| panic!("solve the {name} decks: {error}"));
            assert_eq!(steps.len(), 2, "{name}: both netlists cross the boundary");
            assert!(errors.is_empty(), "{name}: route errors: {errors:?}");

            let ntc_v = signal_voltage(&session, "PA0");
            let expected_ntc_v =
                SUPPLY_V * 10_000.0 / (ntc_resistance_ohms(temperature_c) + 10_000.0);
            assert!(
                (ntc_v - expected_ntc_v).abs() < 1e-9,
                "{name} at {temperature_c} C: the Beta divider on PA0 should be {expected_ntc_v} V, got {ntc_v} V"
            );
            let diode_v = signal_voltage(&session, "PA1");
            assert!(
                (diode_v - expected_diode_v).abs() < 2e-5,
                "{name}: the Shockley load line on PA1 should be {expected_diode_v} V, got {diode_v} V"
            );

            let ntc_code = convert(board, &chip, &mut machine, "adc1", ntc_channel);
            assert_eq!(
                ntc_code,
                expected_adc_count(ntc_v, bits),
                "{name}: channel {ntc_channel} (PA0) must report the solved NTC voltage"
            );
            // The physics claim, independent of the model's pipeline: the
            // count is the full-scale ratio of the node to VDDA, within two
            // 12-bit LSBs at this width (millivolt rounding plus the floor).
            let ideal = ntc_v * f64::from((1u32 << bits) - 1) / SUPPLY_V;
            assert!(
                (f64::from(ntc_code) - ideal).abs() <= f64::from(1u32 << (bits - 11)),
                "{name}: {ntc_code} counts must be within two 12-bit LSBs of the ideal {bits}-bit count {ideal}"
            );
            assert_eq!(
                convert(board, &chip, &mut machine, "adc1", diode_channel),
                expected_adc_count(diode_v, bits),
                "{name}: channel {diode_channel} (PA1) must report the solved diode voltage"
            );
            samples.push((temperature_c, ntc_v, ntc_code));
        }

        assert!(
            samples[2].2 > samples[1].2 && samples[1].2 > samples[0].2,
            "{name}: ADC counts rise with NTC temperature: {samples:?}"
        );
        assert_eq!(
            samples[1].2,
            2047 << (bits - 12),
            "{name}: the 25 C divider is half scale at {bits} bits, not a 12-bit 2047"
        );
    }
}

/// The diode moves to a pad the default deck does not use. On the LQFP144 H7
/// boards that pad reaches ADC2 only: the solved voltage must arrive on ADC2,
/// and the same channel number on ADC1 must not carry it. On every board the
/// channel the deck's default pad (PA1) names must not carry it either.
#[test]
fn a_rerouted_diode_converts_on_the_converter_and_channel_each_descriptor_names() {
    let expected_diode_v = diode_load_line_voltage();
    for board in BOARDS {
        let name = board.profile;
        let bits = board.layout.bits();
        let (pad, adc, channel) = board.other_pad;
        let (chip, mut machine, mut session) = bench(board, Some(pad));
        let pin = &chip.analog_pins[pad];
        assert_eq!(
            (pin.peripheral.as_str(), pin.channel),
            (adc, channel),
            "{name}: {pad} must be {adc} channel {channel}"
        );
        assert_eq!(
            session.binding_errors(),
            &[] as &[RoutingError],
            "{name}: {pad} must bind"
        );
        let cycles = session.cycles_until_boundary(0);
        let (_, errors) = session
            .advance_to(cycles, &mut machine.bus)
            .unwrap_or_else(|error| panic!("solve the rerouted {name} decks: {error}"));
        assert!(errors.is_empty(), "{name}: route errors: {errors:?}");

        let diode_v = signal_voltage(&session, pad);
        assert!(
            (diode_v - expected_diode_v).abs() < 2e-5,
            "{name}: the Shockley load line on {pad} should be {expected_diode_v} V, got {diode_v} V"
        );
        let diode_code = expected_adc_count(diode_v, bits);
        assert_eq!(
            convert(board, &chip, &mut machine, adc, channel),
            diode_code,
            "{name}: {adc} channel {channel} ({pad}) must report the solved diode voltage"
        );
        assert_ne!(
            convert(
                board,
                &chip,
                &mut machine,
                "adc1",
                chip.analog_pins["PA1"].channel
            ),
            diode_code,
            "{name}: the reroute must not also drive the channel PA1 names"
        );
        if adc != "adc1" {
            assert_ne!(
                convert(board, &chip, &mut machine, "adc1", channel),
                diode_code,
                "{name}: {pad} reaches {adc} only; adc1 channel {channel} must not report it"
            );
        }
    }
}

/// A pad with no input on an instantiated converter is refused at binding
/// time. Each refused pad is a real ADC pad of another converter or another
/// package of the same die: the router must not guess a channel for it.
#[test]
fn a_pad_this_package_does_not_bond_to_a_modelled_converter_is_refused() {
    for board in BOARDS {
        let name = board.profile;
        let pad = board.refused_pad;
        let (chip, _machine, session) = bench(board, Some(pad));
        assert!(
            !chip.analog_pin_table().contains_key(pad),
            "{name}: {pad} must not be published as an ADC input"
        );
        let lower = pad.to_ascii_lowercase();
        assert_eq!(
            session.binding_errors(),
            &[RoutingError::NoAdcChannel {
                path: format!("board.analog.{lower}_volts"),
                pad: lower,
            }],
            "{name}: {pad} has no modelled ADC input: the router must say so"
        );
    }
}
