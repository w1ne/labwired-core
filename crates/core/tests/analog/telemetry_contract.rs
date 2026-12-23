// LabWired - Firmware Simulation Platform
// SPDX-License-Identifier: MIT

//! Shared Core/Flex telemetry contract (`docs/telemetry-contract.md`) on real
//! Core traces: stock STM32duino PWM on a Blue Pill (two timers, a flat GPIO,
//! UART) and an AVR pad driving an LED circuit. `LABWIRED_TELEMETRY_OUT=<path>`
//! writes the reference trace; `LABWIRED_BLESS=1` refreshes the golden.

use crate::common::root;
use labwired_config::{ChipDescriptor, SystemManifest};
use labwired_core::bus::SystemBus;
use labwired_core::console::ConsoleCapture;
use labwired_core::cosim::CosimSession;
use labwired_core::cpu::avr::Avr;
use labwired_core::logic_capture::LogicSource;
use labwired_core::system::cortex_m::configure_cortex_m;
use labwired_core::telemetry::*;
use labwired_core::{AdvanceRequest, Machine};
use std::path::Path;

const F103_HZ: u64 = 72_000_000;
/// 20.8 ms simulated: setup, all UART output, ~20 PWM periods per channel.
const RUN: u64 = 1_500_000;
const GOLDEN: &str = "tests/fixtures/telemetry/stm32f103-pwm.core.json";

/// Run the PWM sketch for `RUN` cycles, draining a frame every `batch` cycles.
fn f103_trace(batch: u64) -> TelemetryFrame {
    let chip = ChipDescriptor::from_file(root("configs/chips/stm32f103.yaml")).unwrap();
    let manifest =
        SystemManifest::from_file(root("examples/stm32f103-blue-pill/pwm-system.yaml")).unwrap();
    let mut bus = SystemBus::from_config(&chip, &manifest).unwrap();
    let console = ConsoleCapture::for_manifest(&manifest);
    bus.attach_host_console_echo(console.tapped(), console.heard_sink(), false)
        .unwrap();
    let (cpu, _nvic) = configure_cortex_m(&mut bus);
    let mut m = Machine::new(cpu, bus);
    let elf = std::fs::read(root("tests/fixtures/stm32duino-f103-bluepill-pwm.elf")).unwrap();
    m.load_firmware(&labwired_loader::load_elf_bytes(&elf).unwrap())
        .unwrap();
    let (a, b) = (
        m.bus.find_peripheral_index_by_name("gpioa").unwrap(),
        m.bus.find_peripheral_index_by_name("gpiob").unwrap(),
    );
    let pins = [(a, 6, "PA6"), (a, 1, "PA1"), (b, 12, "PB12")];
    let ids: Vec<PinId> = pins.iter().map(|p| PinId::new("U1", p.2)).collect();
    let levels =
        m.logic_watch(&pins.map(|(peripheral, pin, _)| Some(LogicSource::Pad { peripheral, pin })));
    let initial: Vec<PinSample> = levels
        .iter()
        .zip(&ids)
        .filter_map(|(l, id)| {
            Some(PinSample {
                timestamp_ns: 0,
                part: id.part.clone(),
                pin: id.pin.clone(),
                level: Some((*l)?),
                voltage_v: None,
            })
        })
        .collect();
    let (mut frames, mut cursor, mut serial_seq, mut serial_lost) = (Vec::new(), 0, 0, 0);
    while m.total_cycles < RUN {
        m.advance(AdvanceRequest::run(Some(batch.min(RUN - m.total_cycles))))
            .unwrap();
        let edges = m.logic_read_edges(cursor);
        cursor = edges.cursor;
        let trace = &m.bus.bus_trace;
        serial_lost += bus_trace_lost(trace.evicted(), serial_seq);
        let bytes = trace.uart_bytes_since(serial_seq);
        serial_seq = trace.latest_seq();
        frames.push(TelemetryFrame {
            contract: CONTRACT.into(),
            timestamp_ns: cycles_to_ns(m.total_cycles, F103_HZ).unwrap(),
            dropped: edges.dropped + serial_lost,
            initial: if frames.is_empty() {
                initial.clone()
            } else {
                vec![]
            },
            samples: samples_from_logic(&edges.edges, &ids, F103_HZ),
            serial: serial_from_bus_trace(&bytes, "U1", F103_HZ),
        });
    }
    concat(&frames).expect("Core drains concatenate in time order")
}

#[test]
fn core_pwm_trace_is_batch_invariant_and_matches_the_golden() {
    let (fine, coarse) = (f103_trace(100_000), f103_trace(RUN));
    assert!(
        fine.samples.len() > 60 && !fine.serial.is_empty(),
        "real PWM + UART activity"
    );
    compare(&fine, &coarse, Tolerance::default()).expect("batching never changes the trace");
    let json = serde_json::to_string(&fine).unwrap();
    if let Ok(out) = std::env::var("LABWIRED_TELEMETRY_OUT") {
        std::fs::write(out, &json).unwrap();
    }
    if std::env::var_os("LABWIRED_BLESS").is_some() {
        std::fs::write(root(GOLDEN), &json).unwrap();
    }
    let golden: TelemetryFrame =
        serde_json::from_str(&std::fs::read_to_string(root(GOLDEN)).unwrap()).unwrap();
    compare(&golden, &fine, Tolerance::default()).expect("Core trace semantics unchanged");
    // Negative controls: 1 ns skew, lost edge, wrong identity, lost byte,
    // wrong initial level, run length, serial out of order.
    let mutants: [fn(&mut TelemetryFrame); 7] = [
        |f| f.samples[7].timestamp_ns += 1,
        |f| {
            f.samples.remove(7);
        },
        |f| f.samples[7].pin = "PA7".into(),
        |f| {
            f.serial.pop();
        },
        |f| f.initial[0].level = Some(true),
        |f| f.timestamp_ns += 1,
        |f| {
            let n = f.serial.len() - 1;
            f.serial.swap(0, n);
        },
    ];
    for (i, mutate) in mutants.iter().enumerate() {
        let mut bad = fine.clone();
        mutate(&mut bad);
        assert!(
            compare(&golden, &bad, Tolerance::default()).is_err(),
            "mutant {i} must fail"
        );
    }
}

#[test]
fn core_led_pad_voltage_compares_within_tolerance_only() {
    let manifest: SystemManifest = serde_yaml::from_str(&format!("name: led\nchip: \"{}\"\nexternal_devices: []\ncosim_models:\n  - id: circuit\n    adapter: analog\n    step_ns: 100000\n    inputs: {{ drv_pb1: board.gpio_pad.pb1, ctl_pb1: board.gpio_driven.pb1 }}\n    outputs: {{ in_pb1: board.gpio_in.pb1 }}\n    config:\n      vdd: 5.0\n      netlist_text: |\n        Vdrv_pb1 d_pb1 0 dc 0\n        Sdrv_pb1 d_pb1 pad ctl_pb1 ron=25 roff=1e12\n        R1 pad anode 220\n        DD1 anode 0 LED_RED\n        .model LED_RED D(IS=3.799e-18 N=2 RS=6.416)\n      probes: {{ in_pb1: \"v(pad)\" }}\n      sources: {{ drv_pb1: Vdrv_pb1 }}\n", root("configs/chips/atmega328p.yaml").display())).unwrap();
    let bus = SystemBus::from_config(
        &ChipDescriptor::from_file(root("configs/chips/atmega328p.yaml")).unwrap(),
        &manifest,
    )
    .unwrap();
    let mut cpu = Avr::new();
    cpu.load_words(0, &[0x9A21, 0x9A29, 0xCFFF]); // PB1 output high, park
    let mut m = Machine::new(cpu, bus);
    let mut session = CosimSession::new(&manifest.cosim_models, Path::new("."), &m.bus)
        .unwrap()
        .unwrap();
    m.attach_analog_trace(session.analog_trace_registry());
    while m.total_cycles < 16_000 * 5 {
        session.advance(&mut m, AdvanceRequest::run(None)).unwrap();
    }
    let samples = samples_from_analog(
        &m.analog_trace_snapshot(0),
        &[("circuit.in_pb1", PinId::new("U1", "PB1"))],
    );
    let last = samples
        .last()
        .and_then(|s| s.voltage_v)
        .expect("pad voltage samples");
    assert!(
        last > 4.5 && last < 5.0,
        "loaded pad sits below 5 V: {last}"
    );
    let frame = TelemetryFrame {
        contract: CONTRACT.into(),
        timestamp_ns: samples.last().unwrap().timestamp_ns,
        samples,
        ..Default::default()
    };
    let shifted = |dv: f64| {
        let mut f = frame.clone();
        f.samples
            .iter_mut()
            .for_each(|s| *s.voltage_v.as_mut().unwrap() += dv);
        f
    };
    assert!(
        compare(&frame, &shifted(0.0009), Tolerance::default()).is_ok(),
        "inside 1 mV + 0.1 %"
    );
    assert!(
        compare(&frame, &shifted(0.02), Tolerance::default()).is_err(),
        "20 mV off must fail"
    );
}
