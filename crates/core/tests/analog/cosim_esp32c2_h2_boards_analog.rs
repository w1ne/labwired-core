// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

//! The ESP8684-DevKitM-1-H4X (ESP32-C2) and the ESP32-H2-DevKitM-1-N4S solve
//! the same generic NTC divider and Shockley diode load line through their
//! descriptors' ADC1 pad maps. The deck is the ESP32-C6 one, unchanged: it
//! names only `board.analog.gpio2_volts` / `board.analog.gpio3_volts`. The
//! two chips place those pads on different channels (C2: GPIO0..GPIO4 are
//! ADC1_CH0..CH4; H2: GPIO1..GPIO5 are ADC1_CH0..CH4), so one deck on both
//! boards proves the router reads each `analog_pins:` table. The H2 half is
//! the one that fails under a channel == GPIO assumption; the C2 map is the
//! identity. Nothing in the solver, router or converter is
//! C2- or H2-specific.
//!
//! Both `apb_saradc` blocks are the C3 `Esp32c3ApbSarAdc` one-shot engine at
//! the chip's own base address (the register heads are offset-identical, see
//! esp32c2.yaml and esp32h2.yaml). The conversion is the path ESP-IDF
//! `adc_oneshot_read` drives: program `ONETIME_SAMPLE` with the SAR1 unit
//! bit, the channel and `ONETIME_START`, poll `INT_RAW.APB_SARADC1_DONE`,
//! read `SAR1DATA_STATUS` (channel from bit 13 up, 12-bit sample in [11:0],
//! the `& 0xfff` that `adc_oneshot_ll_get_raw_result` applies) and
//! acknowledge through `INT_CLR`. Each board is asserted separately.

use crate::common;
use common::root;
use labwired_config::{ChipDescriptor, SystemManifest};
use labwired_core::bus::SystemBus;
use labwired_core::cosim::{CosimSession, CosimSignalValue, RoutingError};
use labwired_core::Bus;
use std::path::Path;

const ONETIME_SAMPLE: u64 = 0x20;
const SAR1DATA_STATUS: u64 = 0x2C;
const INT_RAW: u64 = 0x44;
const INT_CLR: u64 = 0x4C;
const SAR1_ONETIME_SAMPLE: u32 = 1 << 31;
const ONETIME_START: u32 = 1 << 29;
const SAR1_DONE: u32 = 1 << 31;

const SUPPLY_V: f64 = 3.3;
const LIMIT_OHMS: f64 = 1_000.0;
const DIODE_IS_A: f64 = 2.52e-9;
const DIODE_N: f64 = 1.752;
const DIODE_RS_OHMS: f64 = 0.568;
const THERMAL_V: f64 = 1.380_649e-23 * 300.0 / 1.602_176_634e-19;

/// The generic ESP32-C6 deck: NTC divider on GPIO2, diode on GPIO3.
const DECK: &str = "examples/esp32c6-devkitc/analog-ntc-diode-system.yaml";

/// One board profile and the facts the test checks against its descriptor.
struct Board {
    system: &'static str,
    /// `apb_saradc` base, ESP-IDF v5.3 `reg_base.h` DR_REG_APB_SARADC_BASE.
    saradc_base: u32,
    /// ESP-IDF v5.3 `interrupts.h` ETS_APB_ADC_INTR_SOURCE.
    intr_source: u32,
    /// ADC1 channel -> pad, ESP-IDF v5.3 `adc_channel.h`.
    adc1_pads: [u8; 5],
    /// Pads with no ADC input; the last one is a bound GPIO on the board.
    non_adc_pads: [&'static str; 2],
}

const BOARDS: [Board; 2] = [
    Board {
        system: "configs/systems/esp8684-devkitm-1-h4x.yaml",
        saradc_base: 0x6004_0000,
        intr_source: 32,
        adc1_pads: [0, 1, 2, 3, 4],
        non_adc_pads: ["GPIO5", "GPIO8"],
    },
    Board {
        system: "configs/systems/esp32h2-devkitm-1-n4s.yaml",
        saradc_base: 0x6000_E000,
        intr_source: 48,
        adc1_pads: [1, 2, 3, 4, 5],
        non_adc_pads: ["GPIO0", "GPIO8"],
    },
];

impl Board {
    /// ADC1 channel of `GPIO<gpio>` per the vendor table.
    fn channel_of(&self, gpio: u8) -> u8 {
        let channel = self.adc1_pads.iter().position(|&pad| pad == gpio);
        channel.unwrap_or_else(|| panic!("{}: GPIO{gpio} is not an ADC1 pad", self.system)) as u8
    }

    /// One SAR1 one-shot conversion of `channel`, as `adc_oneshot_read` runs it.
    fn sample_sar1(&self, bus: &mut SystemBus, channel: u8) -> u32 {
        let base = u64::from(self.saradc_base);
        let word = SAR1_ONETIME_SAMPLE | (u32::from(channel) << 25) | ONETIME_START;
        bus.write_u32(base + ONETIME_SAMPLE, word).unwrap();
        assert_ne!(
            bus.read_u32(base + INT_RAW).unwrap() & SAR1_DONE,
            0,
            "{}: APB_SARADC1_DONE is raised",
            self.system
        );
        let data = bus.read_u32(base + SAR1DATA_STATUS).unwrap();
        bus.write_u32(base + INT_CLR, SAR1_DONE).unwrap();
        assert_eq!(
            (data >> 13) & 0xF,
            u32::from(channel),
            "{}: SAR1DATA_STATUS reports the converted channel",
            self.system
        );
        data & 0xFFF
    }

    fn load(&self) -> (SystemManifest, ChipDescriptor) {
        let system_path = root(self.system);
        let mut profile = SystemManifest::from_file(&system_path)
            .unwrap_or_else(|error| panic!("load {}: {error}", self.system));
        let deck = SystemManifest::from_file(root(DECK))
            .expect("load the generic NTC divider and diode netlists");
        profile.cosim_models = deck.cosim_models;
        let chip_path = system_path.parent().unwrap().join(&profile.chip);
        let chip = ChipDescriptor::from_file(&chip_path)
            .unwrap_or_else(|error| panic!("load the {} descriptor: {error}", self.system));
        (profile, chip)
    }

    /// Load the profile, overlay the generic decks, and build the analog
    /// session.
    fn bench(&self) -> (SystemBus, CosimSession) {
        let system = self.system;
        let (profile, chip) = self.load();
        for (channel, gpio) in self.adc1_pads.iter().enumerate() {
            let pad = format!("GPIO{gpio}");
            assert_eq!(
                chip.analog_pins[&pad].peripheral, "apb_saradc",
                "{system}: {pad} must resolve to APB_SARADC"
            );
            assert_eq!(
                usize::from(chip.analog_pins[&pad].channel),
                channel,
                "{system}: {pad} is ADC1 channel {channel}"
            );
        }
        assert_eq!(
            chip.analog_pins.len(),
            self.adc1_pads.len(),
            "{system}: the board map publishes exactly the five ADC1 pads"
        );
        let saradc = chip
            .peripherals
            .iter()
            .find(|peripheral| peripheral.id == "apb_saradc")
            .unwrap_or_else(|| panic!("{system}: the descriptor declares apb_saradc"));
        assert_eq!(
            saradc.irq,
            Some(self.intr_source),
            "{system}: apb_saradc raises ETS_APB_ADC_INTR_SOURCE"
        );

        let bus = SystemBus::from_config(&chip, &profile)
            .unwrap_or_else(|error| panic!("build the bus for {system}: {error}"));
        let session = CosimSession::new(&profile.cosim_models, Path::new("."), &bus)
            .expect("build analog co-simulation")
            .expect("fixture carries the selected analog devices");
        assert_eq!(
            session.binding_errors(),
            &[] as &[RoutingError],
            "{system} must resolve GPIO2/GPIO3 to APB_SARADC without naming a channel"
        );
        (bus, session)
    }
}

/// Beta-parameter NTC resistance, the model card in the fixture.
fn ntc_resistance_ohms(temperature_c: f64) -> f64 {
    10_000.0 * (3950.0 * (1.0 / (temperature_c + 273.15) - 1.0 / 298.15)).exp()
}

/// Independent Shockley load line at the board's 3.3 V rail, including the
/// diode's series resistance.
fn diode_load_line_voltage() -> f64 {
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

/// The count the model reports for a routed millivolt level on 3.3 V Vref.
fn expected_adc_count(voltage_v: f64) -> u32 {
    let millivolts = (voltage_v * 1000.0).round() as u32;
    millivolts * 4095 / 3300
}

/// The fixed code the model reports for a channel no route has seeded.
fn placeholder_code(channel: u8) -> u32 {
    0x100 + u32::from(channel) * 0x111
}

fn signal_voltage(session: &CosimSession, path: &str) -> f64 {
    match session.signals().get(path) {
        Some(CosimSignalValue::F64(volts)) => *volts,
        other => panic!("expected solved voltage at {path}, got {other:?}"),
    }
}

#[test]
fn esp32c2_and_esp32h2_boards_solve_generic_netlists_on_adc1_pads() {
    let expected_diode_v = diode_load_line_voltage();

    for board in &BOARDS {
        let system = board.system;
        let (ntc_channel, diode_channel) = (board.channel_of(2), board.channel_of(3));
        let (mut bus, mut session) = board.bench();
        let mut cycles = 0;
        let mut samples = Vec::new();

        for temperature_c in [-20.0_f64, 25.0, 85.0] {
            session
                .set_signal_number("ui.ntc.temperature_c", temperature_c)
                .expect("set generic NTC temperature");
            cycles += session.cycles_until_boundary(cycles);
            let (steps, errors) = session
                .advance_to(cycles, &mut bus)
                .unwrap_or_else(|error| panic!("solve {system}: {error}"));
            assert_eq!(steps.len(), 2, "{system}: both netlists cross the boundary");
            assert!(
                errors.is_empty(),
                "{system}: unexpected route errors: {errors:?}"
            );

            let ntc_v = signal_voltage(&session, "board.analog.gpio2_volts");
            let expected_ntc_v =
                SUPPLY_V * 10_000.0 / (ntc_resistance_ohms(temperature_c) + 10_000.0);
            assert!(
                (ntc_v - expected_ntc_v).abs() < 1e-9,
                "{system}: at {temperature_c} C the Beta divider on GPIO2 should be {expected_ntc_v} V, got {ntc_v} V"
            );

            let diode_v = signal_voltage(&session, "board.analog.gpio3_volts");
            assert!(
                (diode_v - expected_diode_v).abs() < 2e-5,
                "{system}: the Shockley load line on GPIO3 should be {expected_diode_v} V, got {diode_v} V"
            );

            let ntc_code = board.sample_sar1(&mut bus, ntc_channel);
            let diode_code = board.sample_sar1(&mut bus, diode_channel);
            assert_eq!(
                ntc_code,
                expected_adc_count(ntc_v),
                "{system}: ADC1 channel {ntc_channel} (GPIO2) must report the solved NTC voltage"
            );
            assert_eq!(
                diode_code,
                expected_adc_count(diode_v),
                "{system}: ADC1 channel {diode_channel} (GPIO3) must report the solved diode voltage"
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
            samples[1].2, 2047,
            "{system}: the 25 C NTC divider is exactly half scale on 3.3 V Vref"
        );
        // An unrouted ADC1 channel keeps the model's fixed placeholder ramp,
        // so a route that landed on the wrong channel (for example GPIO2 on
        // channel 2 of the H2) shows up here as well as in the codes above.
        for channel in (0..5).filter(|c| *c != ntc_channel && *c != diode_channel) {
            assert_eq!(
                board.sample_sar1(&mut bus, channel),
                placeholder_code(channel),
                "{system}: ADC1 channel {channel} is not routed by the deck"
            );
        }
    }
}

/// A pad outside the ADC1 table is refused and does not seed another
/// channel. GPIO0 has no ADC function on the H2 and GPIO5 has none on the
/// C2; a channel == GPIO assumption would accept both. A published pad the
/// deck leaves free still seeds its own channel and only that channel.
#[test]
fn esp32c2_and_esp32h2_pad_maps_refuse_pads_they_do_not_publish() {
    for board in &BOARDS {
        let system = board.system;
        let (mut bus, _session) = board.bench();
        for pad in board.non_adc_pads {
            assert!(
                !bus.set_analog_pad_mv(pad, 1_650),
                "{system}: {pad} is not on the board pad map"
            );
        }
        // The model has 16 channel slots. A refused pad must not seed the
        // slot of its own GPIO number, nor either end of the ADC1 range.
        let refused_slots = board
            .non_adc_pads
            .iter()
            .map(|pad| pad["GPIO".len()..].parse::<u8>().unwrap());
        for channel in refused_slots.chain([0, 4]) {
            assert_eq!(
                board.sample_sar1(&mut bus, channel),
                placeholder_code(channel),
                "{system}: a refused level must not alias onto ADC1 channel {channel}"
            );
        }
        let top_pad = format!("GPIO{}", board.adc1_pads[4]);
        assert!(
            bus.set_analog_pad_mv(&top_pad, 1_650),
            "{system}: {top_pad} is ADC1_CH4"
        );
        assert_eq!(
            board.sample_sar1(&mut bus, 4),
            expected_adc_count(1.65),
            "{system}: {top_pad} seeds ADC1 channel 4"
        );
        assert_eq!(
            board.sample_sar1(&mut bus, 0),
            placeholder_code(0),
            "{system}: the {top_pad} level must not land on channel 0"
        );
    }
}

/// The lowest and highest published pads bind through the router, and an
/// unpublished pad gets a binding error at session build time instead of a
/// silently dropped netlist output.
#[test]
fn esp32c2_and_esp32h2_routers_bind_published_pads_and_refuse_unpublished_ones() {
    for board in &BOARDS {
        let system = board.system;
        let (mut profile, chip) = board.load();
        let outputs = &mut profile.cosim_models[0].outputs;
        for gpio in [board.adc1_pads[0], board.adc1_pads[4]] {
            outputs.insert(
                format!("v_adc_gpio{gpio}"),
                format!("board.analog.gpio{gpio}_volts"),
            );
        }
        let refused: Vec<String> = board
            .non_adc_pads
            .iter()
            .map(|pad| pad.to_lowercase())
            .collect();
        for pad in &refused {
            outputs.insert(format!("v_none_{pad}"), format!("board.analog.{pad}_volts"));
        }
        let bus = SystemBus::from_config(&chip, &profile)
            .unwrap_or_else(|error| panic!("build the bus for {system}: {error}"));
        let session = CosimSession::new(&profile.cosim_models, Path::new("."), &bus)
            .expect("build analog co-simulation")
            .expect("fixture carries the selected analog devices");
        let expected: Vec<RoutingError> = refused
            .iter()
            .map(|pad| RoutingError::NoAdcChannel {
                path: format!("board.analog.{pad}_volts"),
                pad: pad.clone(),
            })
            .collect();
        assert_eq!(
            session.binding_errors(),
            expected.as_slice(),
            "{system}: ADC1_CH0 and ADC1_CH4 pads bind; {refused:?} have no ADC input"
        );
    }
}
