// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

//! One generic deck pair drives four unrelated nRF52840 board profiles and the
//! nRF52832 nRF52-DK into SAADC AIN2/AIN3. The Beta NTC divider and the
//! Shockley diode load line name only `board.analog.<pad>_volts`; each
//! descriptor's `analog_pins:` map selects P0.04 -> AIN2 and P0.05 -> AIN3,
//! and the shared Nordic SAADC model performs the conversion.
//!
//! The profiles are an Arduino Nano 33 BLE, the same board with a BME280 on
//! I2C, an nRF52840-DK and a Seeed XIAO nRF52840 Sense. They differ in board
//! I/O, pull-ups, sensors and package wiring but share the nRF52840 SAADC
//! register interface (PS v1.11 §6.21: SAADC at 0x40007000, ENABLE,
//! RESOLUTION, CH[n].PSELP, EasyDMA RESULT buffer). The same solve, routing and
//! conversion assertions run for every entry, so a new nRF52840 profile needs a
//! descriptor pad map and a profile file, not new engine code. The BME280
//! variant proves an attached sensor does not disturb the analog front end:
//! the sensor owns A4/A5 (P0.31/P0.02) while the decks drive A0/A1
//! (P0.04/P0.05).
//!
//! The nRF52-DK (PCA10040) is a different die: the nRF52832 has 64 KB of RAM
//! and its own descriptor, but the same SAADC block at 0x40007000 and the same
//! AIN pads (nRF52832 PS v1.4). It passes the same assertions through its own
//! `analog_pins:` map, so the deck pair is not tied to one part number.
//!
//! The three imported Renode platforms (`nrf52840`, `nrf52840dk_nrf52840`,
//! `arduino_nano_33_ble`) use the onboarding nRF52840 descriptor, not the
//! top-level one, and pass the same assertions through its pad map. The bare
//! `nrf52840` import carries a potentiometer fixture on SAADC AIN3; the deck's
//! routed P0.05 voltage must still be the value AIN3 converts.
//!
//! The pads are deliberately AIN2/AIN3 rather than the AIN0/AIN1 pair the
//! micro:bit v2 test already covers: this proves the SAADC PSELP selector and
//! the descriptor channel index agree for a non-zero input.
//!
//! The nRF5340-DK runs the same decks on the nRF5340 application core. Its
//! SAADC has the same register map at 0x5000E000 (secure alias), but its pad
//! map is different: P0.04/P0.05 are AIN0/AIN1 (PS v1.5). The row therefore
//! carries its own base and AIN table, and the deck stays unchanged.
//!
//! The nRF54L15-DK runs the same netlists through the nRF54L SAADC field
//! layout (nrfx `hal/nrf_saadc.h`): PSELP selects a GPIO by PORT/PIN/CONNECT,
//! GAIN 2/8 with the 900 mV internal reference is the 3600 mV full scale, and
//! RESULT.MAXCNT/AMOUNT count bytes. P0.04/P0.05 are not analog pads on that
//! part, so the deck outputs are moved to AIN0/AIN1 (P1.04/P1.05); the
//! netlists are unchanged. The smart-ring reference system on the same die
//! carries four I2C sensors and uses P1.11..P1.13 as digital lines; it passes
//! the same assertions. The nRF54L10 and nRF54L05 simulation profiles have
//! their own descriptors with the same SAADC and pads, and pass unchanged.
//!
//! The nRF54LM20-DK has the same nRF54L SAADC at the same base, but nrfx
//! bonds its AINs to other pads: AIN0 = P1.00, AIN1..AIN3 = P1.31..P1.29 and
//! AIN4..AIN7 = P1.06..P1.03. Only its descriptor's `ain_pins` and
//! `analog_pins:` differ; P1.04 converts as AIN6 there, not AIN0.

use crate::common;
use common::root;
use labwired_config::{ChipDescriptor, SystemManifest};
use labwired_core::bus::SystemBus;
use labwired_core::cosim::{CosimSession, CosimSignalValue, RoutingError};
use labwired_core::cpu::CortexM;
use labwired_core::system::cortex_m::configure_cortex_m;
use labwired_core::{Bus, DebugControl, Machine};
use std::path::Path;

const SAADC_BASE: u64 = 0x4000_7000;
/// nRF5340 application core SAADC, secure alias (MDK `NRF_SAADC_S_BASE`).
const NRF5340_SAADC_BASE: u64 = 0x5000_E000;
/// nRF54L15 SAADC, secure alias (nrf54l15.svd GLOBAL_SAADC_S).
const NRF54L15_SAADC_BASE: u64 = 0x500D_5000;
/// PS v1.11 §6.21.7: TASKS_START, TASKS_SAMPLE.
const SAADC_TASKS_START: u64 = 0x000;
const SAADC_TASKS_SAMPLE: u64 = 0x004;
/// PS v1.11 §6.21.7: EVENTS_DONE.
const SAADC_EVENTS_DONE: u64 = 0x108;
const SAADC_ENABLE: u64 = 0x500;
/// CH[n] block at 0x510 + 0x10*n; PSELP is the first word.
const SAADC_CH0_PSELP: u64 = 0x510;
const SAADC_CH1_PSELP: u64 = 0x520;
/// CH[n].CONFIG, the third word of the block.
const SAADC_CH0_CONFIG: u64 = 0x518;
const SAADC_CH1_CONFIG: u64 = 0x528;
/// nRF52 CONFIG reset: GAIN 1/6, internal 600 mV reference, TACQ 10 us.
const NRF52_CONFIG: u32 = 0x0002_0000;
/// nRF54L CONFIG: reset TACQ with GAIN 2/8 against the 900 mV reference.
const NRF54L_CONFIG: u32 = 0x0002_0000 | (7 << 8);
/// PS v1.11 §6.21.7: RESOLUTION, RESULT.PTR/MAXCNT/AMOUNT.
const SAADC_RESOLUTION: u64 = 0x5f0;
const SAADC_RESULT_PTR: u64 = 0x62c;
const SAADC_RESULT_MAXCNT: u64 = 0x630;
const SAADC_RESULT_AMOUNT: u64 = 0x634;

/// nRF52/nRF53 PSELP selectors: 1..=8 select AIN0..7.
fn pselp(_pad: &str, ain: u8) -> u32 {
    u32::from(ain) + 1
}

/// nRF54L PSELP: CONNECT = AnalogInput (bit 30), PORT[11:8], PIN[4:0].
fn nrf54l_pselp(pad: &str, _ain: u8) -> u32 {
    let (port, pin) = pad[1..].split_once('.').expect("Pn.mm pad");
    let port: u32 = port.parse().expect("port number");
    let pin: u32 = pin.parse().expect("pin number");
    (1 << 30) | (port << 8) | pin
}
/// RESOLUTION code 2 is 12 bit (PS v1.11 §6.21.7).
const RESOLUTION_12BIT: u32 = 2;

/// EasyDMA destination, inside the 64 KB nRF52832 RAM as well.
const RESULT_BUFFER: u64 = 0x2000_1000;
/// Parked guest: `b .` at a real flash word, so cycles still advance.
const SPIN_PC: u64 = 0x0000_0040;

struct Board {
    profile: &'static str,
    system: &'static str,
    saadc_base: u64,
    /// Every SAADC pad of the part, `(pad, AIN)`, from its product spec.
    ain_pads: &'static [(&'static str, u8)],
    /// Pads the NTC and diode decks drive.
    deck_pads: [&'static str; 2],
    /// PSELP encoding of `(pad, AIN)`.
    pselp: fn(&str, u8) -> u32,
    /// CH[n].CONFIG word with a 3600 mV full scale.
    ch_config: u32,
    /// RESULT.MAXCNT/AMOUNT units per 16-bit sample.
    bytes_per_count: u32,
}

const NRF52_DECK_PADS: [&str; 2] = ["P0.04", "P0.05"];

/// nRF52840 / nRF52832 AIN0..AIN7 pads (PS v1.11 / v1.4 pin assignments).
const NRF52_AIN_PADS: &[(&str, u8)] = &[
    ("P0.02", 0),
    ("P0.03", 1),
    ("P0.04", 2),
    ("P0.05", 3),
    ("P0.28", 4),
    ("P0.29", 5),
    ("P0.30", 6),
    ("P0.31", 7),
];

/// nRF54L15 AIN0..AIN7 pads: nrfx `SAADC_EXTERNAL_AIN_PSELS` for
/// NRF54L15_XXAA (`bsp/stable/soc/nrfx_soc_defines.h` at 5822caf0).
const NRF54L15_AIN_PADS: &[(&str, u8)] = &[
    ("P1.04", 0),
    ("P1.05", 1),
    ("P1.06", 2),
    ("P1.07", 3),
    ("P1.11", 4),
    ("P1.12", 5),
    ("P1.13", 6),
    ("P1.14", 7),
];

/// nRF54LM20A AIN0..AIN7 pads (nrfx `nrfx_soc_defines.h`
/// `SAADC_EXTERNAL_AIN_PSELS`, `NRF54LM20A_XXAA`).
const NRF54LM20_AIN_PADS: &[(&str, u8)] = &[
    ("P1.00", 0),
    ("P1.31", 1),
    ("P1.30", 2),
    ("P1.29", 3),
    ("P1.06", 4),
    ("P1.05", 5),
    ("P1.04", 6),
    ("P1.03", 7),
];

/// nRF5340 AIN0..AIN7 pads (PS v1.5 aQFN94 pin assignments).
const NRF5340_AIN_PADS: &[(&str, u8)] = &[
    ("P0.04", 0),
    ("P0.05", 1),
    ("P0.06", 2),
    ("P0.07", 3),
    ("P0.25", 4),
    ("P0.26", 5),
    ("P0.27", 6),
    ("P0.28", 7),
];

const BOARDS: &[Board] = &[
    Board {
        profile: "arduino-nano-33-ble",
        system: "configs/systems/arduino-nano-33-ble.yaml",
        saadc_base: SAADC_BASE,
        ain_pads: NRF52_AIN_PADS,
        deck_pads: NRF52_DECK_PADS,
        pselp,
        ch_config: NRF52_CONFIG,
        bytes_per_count: 1,
    },
    Board {
        profile: "arduino-nano-33-ble-bme280",
        system: "configs/systems/arduino-nano-33-ble-bme280.yaml",
        saadc_base: SAADC_BASE,
        ain_pads: NRF52_AIN_PADS,
        deck_pads: NRF52_DECK_PADS,
        pselp,
        ch_config: NRF52_CONFIG,
        bytes_per_count: 1,
    },
    Board {
        profile: "nrf52840-dk",
        system: "configs/systems/nrf52840-dk.yaml",
        saadc_base: SAADC_BASE,
        ain_pads: NRF52_AIN_PADS,
        deck_pads: NRF52_DECK_PADS,
        pselp,
        ch_config: NRF52_CONFIG,
        bytes_per_count: 1,
    },
    Board {
        profile: "seeed-xiao-nrf52840-sense",
        system: "configs/systems/seeed-xiao-nrf52840-sense.yaml",
        saadc_base: SAADC_BASE,
        ain_pads: NRF52_AIN_PADS,
        deck_pads: NRF52_DECK_PADS,
        pselp,
        ch_config: NRF52_CONFIG,
        bytes_per_count: 1,
    },
    Board {
        profile: "nrf52-dk",
        system: "configs/systems/nrf52-dk.yaml",
        saadc_base: SAADC_BASE,
        ain_pads: NRF52_AIN_PADS,
        deck_pads: NRF52_DECK_PADS,
        pselp,
        ch_config: NRF52_CONFIG,
        bytes_per_count: 1,
    },
    // The imported Renode nRF52840 platforms. They load
    // configs/chips/onboarding/nrf52840.yaml (directly or by include), a
    // descriptor separate from configs/chips/nrf52840.yaml.
    Board {
        profile: "nrf52840",
        system: "configs/systems/onboarding/nrf52840.yaml",
        saadc_base: SAADC_BASE,
        ain_pads: NRF52_AIN_PADS,
        deck_pads: NRF52_DECK_PADS,
        pselp,
        ch_config: NRF52_CONFIG,
        bytes_per_count: 1,
    },
    Board {
        profile: "nrf52840dk_nrf52840",
        system: "configs/systems/onboarding/nrf52840dk_nrf52840.yaml",
        saadc_base: SAADC_BASE,
        ain_pads: NRF52_AIN_PADS,
        deck_pads: NRF52_DECK_PADS,
        pselp,
        ch_config: NRF52_CONFIG,
        bytes_per_count: 1,
    },
    Board {
        profile: "arduino_nano_33_ble",
        system: "configs/systems/onboarding/arduino_nano_33_ble.yaml",
        saadc_base: SAADC_BASE,
        ain_pads: NRF52_AIN_PADS,
        deck_pads: NRF52_DECK_PADS,
        pselp,
        ch_config: NRF52_CONFIG,
        bytes_per_count: 1,
    },
    // A different die: the nRF5340 application core has the same SAADC
    // register map at its own base, and the deck pads P0.04/P0.05 are AIN0/AIN1.
    Board {
        profile: "nrf5340dk",
        system: "configs/systems/nrf5340dk.yaml",
        saadc_base: NRF5340_SAADC_BASE,
        ain_pads: NRF5340_AIN_PADS,
        deck_pads: NRF52_DECK_PADS,
        pselp,
        ch_config: NRF52_CONFIG,
        bytes_per_count: 1,
    },
    // The nRF54L field layout; the decks move to AIN0/AIN1.
    Board {
        profile: "nrf54l15dk",
        system: "configs/systems/nrf54l15dk.yaml",
        saadc_base: NRF54L15_SAADC_BASE,
        ain_pads: NRF54L15_AIN_PADS,
        deck_pads: ["P1.04", "P1.05"],
        pselp: nrf54l_pselp,
        ch_config: NRF54L_CONFIG,
        bytes_per_count: 2,
    },
    // The same die with four I2C sensors and P1.11..P1.13 used as digital
    // lines: the decks still reach AIN0/AIN1.
    Board {
        profile: "smart-ring",
        system: "configs/systems/smart-ring.yaml",
        saadc_base: NRF54L15_SAADC_BASE,
        ain_pads: NRF54L15_AIN_PADS,
        deck_pads: ["P1.04", "P1.05"],
        pselp: nrf54l_pselp,
        ch_config: NRF54L_CONFIG,
        bytes_per_count: 2,
    },
    // Smaller dies of the same family, each with its own descriptor.
    Board {
        profile: "nrf54l10-sim",
        system: "configs/systems/nrf54l10-sim.yaml",
        saadc_base: NRF54L15_SAADC_BASE,
        ain_pads: NRF54L15_AIN_PADS,
        deck_pads: ["P1.04", "P1.05"],
        pselp: nrf54l_pselp,
        ch_config: NRF54L_CONFIG,
        bytes_per_count: 2,
    },
    Board {
        profile: "nrf54l05-sim",
        system: "configs/systems/nrf54l05-sim.yaml",
        saadc_base: NRF54L15_SAADC_BASE,
        ain_pads: NRF54L15_AIN_PADS,
        deck_pads: ["P1.04", "P1.05"],
        pselp: nrf54l_pselp,
        ch_config: NRF54L_CONFIG,
        bytes_per_count: 2,
    },
    // The same SAADC with other AIN pads: the decks drive AIN0/AIN1 at
    // P1.00/P1.31.
    Board {
        profile: "nrf54lm20dk",
        system: "configs/systems/nrf54lm20dk.yaml",
        saadc_base: NRF54L15_SAADC_BASE,
        ain_pads: NRF54LM20_AIN_PADS,
        deck_pads: ["P1.00", "P1.31"],
        pselp: nrf54l_pselp,
        ch_config: NRF54L_CONFIG,
        bytes_per_count: 2,
    },
];

/// One deck pair shared by every profile: the netlists never name the board.
const DECK: &str = "examples/arduino-nano-33-ble/analog-ntc-diode-system.yaml";

/// Beta-parameter NTC resistance, the model card in the fixture.
fn ntc_resistance_ohms(temperature_c: f64) -> f64 {
    10_000.0 * (3950.0 * (1.0 / (temperature_c + 273.15) - 1.0 / 298.15)).exp()
}

/// Independent Shockley load line, including the diode's series resistance.
fn diode_load_line_voltage() -> f64 {
    const SUPPLY_V: f64 = 3.3;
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

/// The code the SAADC model must produce for a routed pad voltage.
///
/// The router converts volts to `u16` millivolts by rounding, and the SAADC
/// computes `(VP - VN) * gain / reference * 2^bits` with integer arithmetic.
/// Gain 1/6 at the nRF52 600 mV reference and gain 2/8 at the nRF54L 900 mV
/// reference are both a 3600 mV full scale, so single-ended at 12-bit
/// resolution the code is `mv * 4096 / 3600`, truncated, on every board.
fn expected_saadc_code(voltage_v: f64) -> u16 {
    let millivolts = (voltage_v * 1000.0).round() as i64;
    ((millivolts * 4096) / (6 * 600)).clamp(0, 4095) as u16
}

/// Wrap the board bus in the production `Machine`, parked on a branch-to-self
/// guest, so a conversion completes through the same boundary firmware uses.
fn board_machine(mut bus: SystemBus) -> Machine<CortexM> {
    bus.write_u16(SPIN_PC, 0xe7fe).expect("write b ."); // b .
    let (mut cpu, _) = configure_cortex_m(&mut bus);
    cpu.pc = SPIN_PC as u32;
    // Top of the smallest RAM in BOARDS (nRF52832, 64 KB).
    cpu.sp = 0x2001_0000;
    let mut machine = Machine::new(cpu, bus);
    machine.config.peripheral_tick_interval = 1;
    machine.bus.config.peripheral_tick_interval = 1;
    machine
}

/// Run one SAADC EasyDMA scan of two configured channel slots, the register
/// sequence a driver performs: ENABLE, RESOLUTION, PSELP, RESULT.PTR/MAXCNT,
/// START, SAMPLE.
///
/// `pselp` is the pair of physical inputs each converter slot samples.
fn saadc_scan(machine: &mut Machine<CortexM>, board: &Board, pselp: [u32; 2]) -> [u16; 2] {
    let base = board.saadc_base;
    let bus = &mut machine.bus;
    bus.write_u32(base + SAADC_ENABLE, 1).expect("enable SAADC");
    bus.write_u32(base + SAADC_RESOLUTION, RESOLUTION_12BIT)
        .expect("select 12-bit resolution");
    bus.write_u32(base + SAADC_CH0_PSELP, pselp[0])
        .expect("select CH0 positive input");
    bus.write_u32(base + SAADC_CH1_PSELP, pselp[1])
        .expect("select CH1 positive input");
    bus.write_u32(base + SAADC_CH0_CONFIG, board.ch_config)
        .expect("configure CH0 gain and reference");
    bus.write_u32(base + SAADC_CH1_CONFIG, board.ch_config)
        .expect("configure CH1 gain and reference");
    bus.write_u32(base + SAADC_RESULT_PTR, RESULT_BUFFER as u32)
        .expect("point EasyDMA at the result buffer");
    bus.write_u32(base + SAADC_RESULT_MAXCNT, 2 * board.bytes_per_count)
        .expect("sized for two samples");
    bus.write_u32(base + SAADC_EVENTS_DONE, 0)
        .expect("clear DONE");
    bus.write_u32(base + SAADC_TASKS_START, 1)
        .expect("start acquisition");
    bus.write_u32(base + SAADC_TASKS_SAMPLE, 1)
        .expect("trigger one scan");

    for _ in 0..64 {
        machine.run(Some(1)).expect("advance the guest one cycle");
        if machine
            .bus
            .read_u32(base + SAADC_RESULT_AMOUNT)
            .expect("read RESULT.AMOUNT")
            == 2 * board.bytes_per_count
        {
            let bus = &mut machine.bus;
            assert_ne!(
                bus.read_u32(base + SAADC_EVENTS_DONE)
                    .expect("read EVENTS_DONE"),
                0,
                "a nonempty scan latches DONE"
            );
            return [
                bus.read_u16(RESULT_BUFFER).expect("read sample 0"),
                bus.read_u16(RESULT_BUFFER + 2).expect("read sample 1"),
            ];
        }
    }
    panic!("SAADC scan did not fill the two-sample buffer");
}

fn run_board(board: &Board) {
    let system_path = root(board.system);
    let mut profile = SystemManifest::from_file(&system_path)
        .unwrap_or_else(|e| panic!("load {} profile: {e}", board.profile));
    assert_eq!(profile.name, board.profile);

    let analog = SystemManifest::from_file(root(DECK))
        .unwrap_or_else(|e| panic!("load generic decks for {}: {e}", board.profile));
    assert!(
        analog.external_devices.is_empty(),
        "{}: the generic decks add no external device",
        board.profile
    );
    profile.cosim_models = analog.cosim_models;
    // Move the deck outputs to this part's analog pads; the netlists stay.
    let pad_volts = |pad: &str| format!("board.analog.{}_volts", pad.to_lowercase());
    let [ntc_path, diode_path] = board.deck_pads.map(pad_volts);
    for model in &mut profile.cosim_models {
        for output in model.outputs.values_mut() {
            for (from, to) in NRF52_DECK_PADS.iter().zip([&ntc_path, &diode_path]) {
                if *output == pad_volts(from) {
                    *output = to.clone();
                }
            }
        }
    }

    let chip_path = system_path.parent().unwrap().join(&profile.chip);
    let chip = ChipDescriptor::from_file(&chip_path)
        .unwrap_or_else(|e| panic!("load {} descriptor: {e}", board.profile));
    // The full AIN map, not just the two routed pads: a wrong channel index
    // sends a solved voltage to an input firmware never converts.
    assert_eq!(
        chip.analog_pins.len(),
        board.ain_pads.len(),
        "{}: the descriptor maps exactly the part's AIN pads",
        board.profile
    );
    for &(pad, channel) in board.ain_pads {
        assert_eq!(
            chip.analog_pins[pad].peripheral, "saadc",
            "{}: {pad} must name the SAADC",
            board.profile
        );
        assert_eq!(
            chip.analog_pins[pad].channel, channel,
            "{}: {pad} must be AIN{channel}",
            board.profile
        );
    }

    let ain_of = |pad: &str| {
        board
            .ain_pads
            .iter()
            .find(|(p, _)| *p == pad)
            .map(|(_, ain)| *ain)
            .unwrap_or_else(|| panic!("{}: {pad} is not an AIN pad", board.profile))
    };
    let deck_pselp = board.deck_pads.map(|pad| (board.pselp)(pad, ain_of(pad)));
    // A mapped pad the decks do not drive: AIN0 on the nRF52 parts, AIN2 on
    // the nRF5340 and the nRF54L15.
    let (idle_pad, idle_ain) = *board
        .ain_pads
        .iter()
        .find(|(pad, _)| !board.deck_pads.contains(pad))
        .expect("an undriven AIN pad");
    let idle_pselp = (board.pselp)(idle_pad, idle_ain);

    let bus = SystemBus::from_config(&chip, &profile)
        .unwrap_or_else(|e| panic!("build {} bus: {e}", board.profile));
    let mut machine = board_machine(bus);
    let mut session = CosimSession::new(&profile.cosim_models, Path::new("."), &machine.bus)
        .unwrap_or_else(|e| panic!("build {} co-simulation: {e}", board.profile))
        .unwrap_or_else(|| panic!("{} deck carries both analog devices", board.profile));
    assert_eq!(
        session.binding_errors(),
        &[] as &[RoutingError],
        "{} generic decks must resolve through {:?} to the SAADC",
        board.profile,
        board.deck_pads
    );

    let expected_diode_v = diode_load_line_voltage();
    assert!(
        (0.3..0.9).contains(&expected_diode_v),
        "{}: the load line sits inside the reset 3600 mV full scale, got {expected_diode_v} V",
        board.profile
    );
    let mut cycles = 0;
    let mut samples = Vec::new();
    for temperature_c in [-20.0_f64, 25.0, 85.0] {
        session
            .set_signal_number("ui.ntc.temperature_c", temperature_c)
            .unwrap_or_else(|e| panic!("set {} NTC temperature: {e}", board.profile));
        cycles += session.cycles_until_boundary(cycles);
        let (steps, errors) = session
            .advance_to(cycles, &mut machine.bus)
            .unwrap_or_else(|e| panic!("solve {} analog decks: {e}", board.profile));
        assert_eq!(
            steps.len(),
            2,
            "{}: both decks cross the 1 us boundary",
            board.profile
        );
        assert!(
            errors.is_empty(),
            "{}: unexpected route errors: {errors:?}",
            board.profile
        );

        let ntc_v = signal_voltage(&session, &ntc_path);
        let expected_ntc_v = 3.3 * 10_000.0 / (ntc_resistance_ohms(temperature_c) + 10_000.0);
        assert!(
            (ntc_v - expected_ntc_v).abs() < 1e-9,
            "{} at {temperature_c} C: Beta divider should be {expected_ntc_v} V, got {ntc_v} V",
            board.profile
        );
        let diode_v = signal_voltage(&session, &diode_path);
        assert!(
            (diode_v - expected_diode_v).abs() < 2e-5,
            "{}: Shockley load line should be {expected_diode_v} V, got {diode_v} V",
            board.profile
        );

        let codes = saadc_scan(&mut machine, board, deck_pselp);
        let expected_codes = [expected_saadc_code(ntc_v), expected_saadc_code(diode_v)];
        assert_eq!(
            codes, expected_codes,
            "{}: the firmware-visible SAADC EasyDMA buffer must report the solved NTC and diode voltages",
            board.profile
        );
        samples.push((temperature_c, ntc_v, codes[0]));
    }

    assert!(
        samples[2].1 > samples[1].1 && samples[1].1 > samples[0].1,
        "{}: the divider voltage rises with NTC temperature: {samples:?}",
        board.profile
    );
    assert!(
        samples[2].2 > samples[1].2 && samples[1].2 > samples[0].2,
        "{}: SAADC codes track the solved temperature-dependent voltage: {samples:?}",
        board.profile
    );
    assert_eq!(
        samples[1].2, 1877,
        "{}: the 25 C NTC divider is half of the 3600 mV full scale",
        board.profile
    );

    // This AIN is in the descriptor's pad map but no netlist drives it: the
    // scan must read the model's explicit ground, not the neighbour's result.
    assert_eq!(
        saadc_scan(&mut machine, board, [idle_pselp, idle_pselp]),
        [0, 0],
        "{}: an unrouted analog pad stays at 0 mV instead of taking a routed input",
        board.profile
    );
}

#[test]
fn nrf52840_family_nrf5340_and_nrf54l15_ntc_and_diode_netlists_reach_saadc_end_to_end() {
    for board in BOARDS {
        run_board(board);
    }
}
