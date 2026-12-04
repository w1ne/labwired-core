// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

//! Generic MNA devices route through every Silicon Labs Series-2 profile
//! (BRD2709A, the imported xG26 radio boards, BRD4186C / EFR32MG24 and
//! BRD4402A / EFR32xG22) into the part's `efr32s2_iadc`. The same NTC,
//! Shockley diode and divider decks proven on the SAMD, STM32, nRF52, AVR, RA,
//! RP2040 and i.MX RT boards name only `board.analog.<pad>_volts`; each
//! descriptor's `analog_pins:` map turns PD02 (the BRD2709A MIKROE_AN pad),
//! PA05 and PC03 into the IADC's `(port << 4) | pin` pad selection.
//!
//! Each conversion goes through the register path an `analogRead` takes:
//! CMU clock gate, `EN.EN`, `SINGLE.PORTPOS/PINPOS`, `CMD.SINGLESTART`, wait
//! for `STATUS.SINGLEFIFODV`, pop `SINGLEFIFODATA`.
//!
//! The model does not gate conversions on the GPIO analog-bus allocation
//! (`gpio_busalloc`): bus allocation is not part of this proof.

use crate::common::root;
use labwired_config::{ChipDescriptor, SystemManifest};
use labwired_core::bus::SystemBus;
use labwired_core::cosim::{CosimSession, CosimSignalValue, RoutingError};
use labwired_core::cpu::CortexM;
use labwired_core::system::cortex_m::configure_cortex_m;
use labwired_core::{Bus, DebugControl, Machine};
use std::collections::BTreeSet;
use std::path::Path;

const DECK: &str = "examples/brd2709a/analog-ntc-diode-system.yaml";

/// `CMU_CLKEN0` and its IADC0 bit (`_CMU_CLKEN0_IADC0_SHIFT` = 10).
const CMU_CLKEN0: u64 = 0x4000_8064;
const CLKEN0_IADC0: u32 = 1 << 10;

/// `IADC_TypeDef` offsets (efr32mg26 CMSIS, sisdk-2025.6). The efr32mg24 and
/// efr32bg22 `IADC_TypeDef` layouts are identical.
const IADC_EN: u64 = 0x04;
const IADC_CMD: u64 = 0x0C;
const IADC_STATUS: u64 = 0x14;
const IADC_SINGLEFIFODATA: u64 = 0x74;
const IADC_SINGLE: u64 = 0x98;
const EN_EN: u32 = 1;
const CMD_SINGLESTART: u32 = 1;
const STATUS_SINGLEFIFODV: u32 = 1 << 8;
/// `SINGLE.PORTPOS` for port A; B..D follow it (`_IADC_SINGLE_PORTPOS_PORTA`).
const PORTPOS_PORTA: u32 = 0x8;

const VREF_MV: u64 = 3_300;

/// Parked `b .` guest in SRAM, so a conversion advances through the
/// production `Machine` bus-tick phase without a firmware image.
const SPIN_PC: u32 = 0x2000_0100;
const STACK_TOP: u32 = 0x2000_4000;

/// One Series-2 profile: its `IADC0_S_BASE`, `IADC_IRQn` and the package's
/// `GPIO_P[A-D]_MASK` bonded-pad masks from the CMSIS part header
/// (simplicity_sdk sisdk-2025.6) that names the board's part.
struct Board {
    system: &'static str,
    part: &'static str,
    iadc_base: u64,
    iadc_irq: u32,
    port_masks: [u16; 4],
}

const XG26_IM48_B510: [u16; 4] = [0x00FF, 0x000F, 0x03FF, 0x003F];
const IM48_B2X0_B4X0: [u16; 4] = [0x03FF, 0x003F, 0x03FF, 0x003F];
const XG26_IM68: [u16; 4] = [0x3FFF, 0x03FF, 0x3FFF, 0x07FF];
const BG22_IM40: [u16; 4] = [0x01FF, 0x001F, 0x00FF, 0x000F];

const fn board(
    system: &'static str,
    part: &'static str,
    iadc_base: u64,
    iadc_irq: u32,
    port_masks: [u16; 4],
) -> Board {
    Board {
        system,
        part,
        iadc_base,
        iadc_irq,
        port_masks,
    }
}

/// The xG26/xG24 IADC0 sits at 0x4900_4000, the xG22's at 0x4A00_4000;
/// `IADC_IRQn` is 65 on xG26, 49 on xG24 and 48 on xG22.
/// Radio-board parts are the ones each board's `hardware/board/component/
/// <board>.slcc` names in simplicity_sdk.
const BOARDS: [Board; 11] = [
    board(
        "configs/systems/brd2709a.yaml",
        "efr32mg26b510f3200im48",
        0x4900_4000,
        65,
        XG26_IM48_B510,
    ),
    board(
        "configs/systems/onboarding/efr32mg26.yaml",
        "efr32mg26b510f3200im48",
        0x4900_4000,
        65,
        XG26_IM48_B510,
    ),
    board(
        "configs/systems/onboarding/brd4116a.yaml",
        "efr32mg26b410f3200im48",
        0x4900_4000,
        65,
        IM48_B2X0_B4X0,
    ),
    board(
        "configs/systems/onboarding/brd4117a.yaml",
        "efr32mg26b420f3200im48",
        0x4900_4000,
        65,
        IM48_B2X0_B4X0,
    ),
    board(
        "configs/systems/onboarding/brd4118a.yaml",
        "efr32mg26b510f3200il136",
        0x4900_4000,
        65,
        [0xFFFF; 4],
    ),
    board(
        "configs/systems/onboarding/brd4120a.yaml",
        "efr32mg26b410f3200im68",
        0x4900_4000,
        65,
        XG26_IM68,
    ),
    board(
        "configs/systems/onboarding/brd4121a.yaml",
        "efr32mg26b420f3200im68",
        0x4900_4000,
        65,
        XG26_IM68,
    ),
    board(
        "configs/systems/onboarding/efr32mg24.yaml",
        "efr32mg24b220f1536im48",
        0x4900_4000,
        49,
        IM48_B2X0_B4X0,
    ),
    board(
        "configs/systems/onboarding/brd4186c.yaml",
        "efr32mg24b210f1536im48",
        0x4900_4000,
        49,
        IM48_B2X0_B4X0,
    ),
    board(
        "configs/systems/onboarding/efr32xg22.yaml",
        "efr32bg22c224f512im40",
        0x4A00_4000,
        48,
        BG22_IM40,
    ),
    board(
        "configs/systems/onboarding/brd4402a.yaml",
        "efr32bg22c224f512im40",
        0x4A00_4000,
        48,
        BG22_IM40,
    ),
];

fn ntc_resistance_ohms(temperature_c: f64) -> f64 {
    10_000.0 * (3950.0 * (1.0 / (temperature_c + 273.15) - 1.0 / 298.15)).exp()
}

/// Independent Shockley load line on the deck's 3.3 V rail, including RS.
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

/// The model's 12-bit right-aligned code: floor(mV * 4096 / VREF), saturated.
fn expected_code(volts: f64) -> u32 {
    let millivolts = (volts * 1000.0).round() as u64;
    ((millivolts * 4096 / VREF_MV) as u32).min(4095)
}

fn board_machine(chip: &ChipDescriptor, manifest: &SystemManifest) -> Machine<CortexM> {
    let mut bus = SystemBus::from_config(chip, manifest).expect("build the board bus");
    bus.write_u16(u64::from(SPIN_PC), 0xe7fe)
        .expect("write b .");
    let (mut cpu, _nvic) = configure_cortex_m(&mut bus);
    cpu.pc = SPIN_PC;
    cpu.sp = STACK_TOP;
    let mut machine = Machine::new(cpu, bus);
    machine.config.peripheral_tick_interval = 1;
    machine.bus.config.peripheral_tick_interval = 1;
    machine
}

/// The `analogRead` bring-up: clock the IADC, then set `EN.EN`.
fn enable_iadc(machine: &mut Machine<CortexM>, base: u64) {
    let bus = &mut machine.bus;
    bus.write_u32(CMU_CLKEN0, CLKEN0_IADC0)
        .expect("clock IADC0");
    bus.write_u32(base + IADC_EN, EN_EN).expect("enable IADC0");
}

/// One single conversion on `PORTPOS/PINPOS`, popped from the single FIFO.
fn read_pad(machine: &mut Machine<CortexM>, base: u64, port: u8, pin: u8) -> u32 {
    let single = ((PORTPOS_PORTA + u32::from(port)) << 12) | (u32::from(pin) << 8);
    machine
        .bus
        .write_u32(base + IADC_SINGLE, single)
        .expect("select the pad");
    machine
        .bus
        .write_u32(base + IADC_CMD, CMD_SINGLESTART)
        .expect("start the conversion");
    for _ in 0..1_000 {
        let status = machine
            .bus
            .read_u32(base + IADC_STATUS)
            .expect("read STATUS");
        if status & STATUS_SINGLEFIFODV != 0 {
            return machine
                .bus
                .read_u32(base + IADC_SINGLEFIFODATA)
                .expect("pop SINGLEFIFODATA");
        }
        machine.run(Some(1)).expect("advance the guest one cycle");
    }
    panic!(
        "P{}{pin:02}: STATUS.SINGLEFIFODV never set",
        char::from(b'A' + port)
    );
}

/// Load a Series-2 profile, overlay the deck's `cosim_models`, and build the
/// machine and co-simulation.
fn bench(board: &Board) -> (Machine<CortexM>, CosimSession) {
    let system_path = root(board.system);
    let mut profile = SystemManifest::from_file(&system_path).expect("load the Series-2 profile");
    let deck = SystemManifest::from_file(root(DECK)).expect("load the generic analog deck");
    profile.cosim_models = deck.cosim_models;
    let chip_path = system_path.parent().unwrap().join(&profile.chip);
    let chip = ChipDescriptor::from_file(&chip_path).expect("load the Series-2 descriptor");

    let machine = board_machine(&chip, &profile);
    let session = CosimSession::new(&profile.cosim_models, Path::new("."), &machine.bus)
        .expect("build analog co-simulation")
        .expect("fixture carries the analog devices");
    assert_eq!(
        session.binding_errors(),
        &[] as &[RoutingError],
        "{}: the generic netlists must resolve through PD02/PA05/PC03 to IADC0 inputs 50/5/35",
        board.system
    );
    (machine, session)
}

#[test]
fn series2_analog_pins_cover_exactly_each_package_gpio_pads() {
    for board in &BOARDS {
        let system_path = root(board.system);
        let profile = SystemManifest::from_file(&system_path).expect("load the Series-2 profile");
        let chip = ChipDescriptor::from_file(system_path.parent().unwrap().join(&profile.chip))
            .expect("load the Series-2 descriptor");
        let mapped: BTreeSet<&str> = chip.analog_pins.keys().map(String::as_str).collect();
        let package: BTreeSet<String> = ['A', 'B', 'C', 'D']
            .into_iter()
            .zip(board.port_masks)
            .flat_map(|(port, mask)| {
                (0..16)
                    .filter(move |pin| mask & (1 << pin) != 0)
                    .map(move |pin| format!("P{port}{pin:02}"))
            })
            .collect();
        let package: BTreeSet<&str> = package.iter().map(String::as_str).collect();
        assert_eq!(
            mapped, package,
            "{}: analog_pins is the {} GPIO pad set",
            board.system, board.part
        );
        let iadc = chip
            .peripherals
            .iter()
            .find(|p| p.r#type == "efr32s2_iadc")
            .unwrap_or_else(|| panic!("{}: declares an efr32s2_iadc", board.system));
        assert_eq!(
            iadc.base_address, board.iadc_base,
            "{}: IADC0_S_BASE of {}",
            board.system, board.part
        );
        assert_eq!(
            iadc.irq,
            Some(board.iadc_irq),
            "{}: IADC_IRQn of {}",
            board.system,
            board.part
        );
        // Each pad selects `(port << 4) | pin` on the declared IADC, so a
        // swapped channel on a pad the deck does not drive still fails here.
        for (pad, pin_fn) in &chip.analog_pins {
            let port = pad.as_bytes()[1] - b'A';
            let pin: u8 = pad[2..].parse().unwrap();
            assert_eq!(
                (pin_fn.peripheral.as_str(), pin_fn.channel),
                (iadc.id.as_str(), (port << 4) | pin),
                "{}: {pad} channel",
                board.system
            );
        }
    }
}

#[test]
fn series2_ntc_diode_divider_reach_iadc0_end_to_end() {
    for board in &BOARDS {
        ntc_diode_divider_reach_iadc0(board);
    }
}

fn ntc_diode_divider_reach_iadc0(board: &Board) {
    let name = board.system;
    let base = board.iadc_base;
    let (mut machine, mut session) = bench(board);
    enable_iadc(&mut machine, base);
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
        assert_eq!(
            steps.len(),
            3,
            "{name}: all three netlists cross the 1 us boundary"
        );
        assert!(
            errors.is_empty(),
            "{name}: unexpected route errors: {errors:?}"
        );

        let ntc_v = signal_voltage(&session, "board.analog.pd02_volts");
        let expected_ntc_v = 3.3 * 10_000.0 / (ntc_resistance_ohms(temperature_c) + 10_000.0);
        assert!(
            (ntc_v - expected_ntc_v).abs() < 1e-9,
            "{name}: at {temperature_c} C the Beta divider should be {expected_ntc_v} V, got {ntc_v} V"
        );
        let diode_v = signal_voltage(&session, "board.analog.pa05_volts");
        assert!(
            (diode_v - expected_diode_v).abs() < 2e-5,
            "{name}: the Shockley load line should be {expected_diode_v} V, got {diode_v} V"
        );
        let divider_v = signal_voltage(&session, "board.analog.pc03_volts");
        assert!(
            (divider_v - expected_divider_v).abs() < 1e-9,
            "{name}: the divider should be {expected_divider_v} V, got {divider_v} V"
        );

        let ntc_code = read_pad(&mut machine, base, 3, 2);
        assert_eq!(
            ntc_code,
            expected_code(ntc_v),
            "{name}: PD02 reports the solved NTC voltage"
        );
        assert_eq!(
            read_pad(&mut machine, base, 0, 5),
            expected_code(diode_v),
            "{name}: PA05 reports the solved diode voltage"
        );
        assert_eq!(
            read_pad(&mut machine, base, 2, 3),
            expected_code(divider_v),
            "{name}: PC03 reports the solved divider voltage"
        );
        // Same pin number on the other ports, which no deck drives: the PC03
        // level must not leak through a mux that ignores PORTPOS.
        assert_eq!(
            read_pad(&mut machine, base, 0, 3),
            0,
            "{name}: PA03 is unrouted"
        );
        assert_eq!(
            read_pad(&mut machine, base, 3, 3),
            0,
            "{name}: PD03 is unrouted"
        );
        samples.push((ntc_v, ntc_code));
    }

    assert!(
        samples[2].0 > samples[1].0 && samples[1].0 > samples[0].0,
        "{name}: the divider voltage rises with NTC temperature: {samples:?}"
    );
    assert!(
        samples[2].1 > samples[1].1 && samples[1].1 > samples[0].1,
        "{name}: IADC codes track the solved temperature-dependent voltage: {samples:?}"
    );
    assert_eq!(
        samples[1].1,
        expected_code(1.65),
        "{name}: the 25 C NTC divider is half scale on the 3.3 V reference"
    );
}
