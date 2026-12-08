//! The browser engine steps a manifest's `cosim_models` the way `labwired test`
//! does.
//!
//! Firmware is the committed NUCLEO-F401RE Arduino blink image the CLI routing
//! test uses: it drives PA5 (LD2) high at cycle ~6072 and holds it for 500 ms,
//! so the RC node below charges from a pin level the firmware really produced.

use crate::{SystemManifest, WasmSimulator};
use labwired_config::ChipDescriptor;
use labwired_core::analog::AnalogChannel;
use labwired_core::console::ConsoleCapture;
use labwired_core::cosim::CosimSignalValue;
use labwired_core::system::cortex_m::configure_cortex_m;
use labwired_core::{AdvanceRequest, Cpu, Machine};
use wasm_bindgen::JsValue;

const CHIP_YAML: &str = include_str!("../../../configs/chips/stm32f401.yaml");
const FIRMWARE: &[u8] = include_bytes!("../../../tests/fixtures/stm32f401-blinky.elf");
const INA219_CHIP_YAML: &str = include_str!("../../../configs/chips/stm32f103.yaml");
const INA219_FIRMWARE: &[u8] = include_bytes!("../tests/fixtures/ina219-power-lab.elf");
const INA219_SYSTEM: &str = r#"
name: "wasm-ina219-calibration"
chip: "stm32f103c8"
external_devices:
  - id: "ina219"
    type: "ina219"
    connection: "i2c1"
    config:
      i2c_address: 0x40
"#;

const PLAIN_SYSTEM: &str = r#"
name: "wasm-blinky"
chip: "stm32f401"
external_devices: []
"#;

/// 10 kOhm / 100 nF low-pass on PA5, output on PA0's ADC channel: tau = 1 ms.
const RC_SYSTEM: &str = r#"
name: "wasm-blinky-rc"
chip: "stm32f401"
external_devices: []
cosim_models:
  - id: rc
    adapter: analog
    step_ns: 100000
    inputs: { gpio: board.gpio.pa5 }
    outputs: { v_out: board.analog.pa0_volts }
    config:
      netlist_text: |
        * RC low-pass driven by PA5
        Vgpio in 0 dc 0
        R1 in out 10k
        C1 out 0 100n
      probes: { v_out: "v(out)" }
      sources: { gpio: Vgpio }
"#;

fn build(system_yaml: &str) -> WasmSimulator {
    WasmSimulator::new_from_config(system_yaml, CHIP_YAML, FIRMWARE, JsValue::NULL)
        .unwrap_or_else(|_| panic!("simulator builds from:\n{system_yaml}"))
}

fn manifest(system_yaml: &str) -> SystemManifest {
    serde_yaml::from_str(system_yaml).expect("parse system manifest")
}

/// 84 MHz, so 1 ms is 84 000 cycles.
const CYCLES_PER_MS: u64 = 84_000;

fn step_until(sim: &mut WasmSimulator, total_cycles: u64, batch: u32) {
    while sim.machine.as_ref().expect("machine").total_cycles < total_cycles {
        let executed = sim
            .step_batch(batch)
            .unwrap_or_else(|_| panic!("step_batch failed"));
        assert!(executed > 0, "step_batch made no progress");
    }
}

#[test]
fn work_limited_cosim_call_bounds_total_fuel_across_model_boundaries() {
    let mut sim = build(RC_SYSTEM);
    let report = sim
        .step_batch_with_work_limit_recorded(50_000, 10_000)
        .unwrap_or_else(|_| panic!("bounded co-simulation step failed"));
    assert!(report.work_limit_reached);
    assert_eq!(report.executed_cycles, 10_000);
    assert_eq!(sim.machine.as_ref().unwrap().total_cycles, 10_000);
    assert!(sim.analog_trace_batch(0).samples.len() >= 2);
}

/// The RC demo, end to end through the browser entry points: the constructor
/// builds the session, `step_batch` steps it, and `analog_trace_snapshot`
/// reads a charge curve driven by the pin the firmware set.
#[test]
fn step_batch_charges_the_rc_node_from_the_firmware_driven_pin() {
    let mut sim = build(RC_SYSTEM);
    assert!(sim.cosim.is_some(), "cosim_models must build a session");

    // A step_batch budget is spent in full across model boundaries, not cut
    // short at the first one (8400 cycles).
    let executed = sim.step_batch(50_000).unwrap_or_else(|_| panic!("step"));
    assert!(
        executed >= 50_000,
        "step_batch(50000) stopped at {executed} cycles"
    );
    step_until(&mut sim, 2 * CYCLES_PER_MS + CYCLES_PER_MS / 10, 20_000);

    let first = sim.analog_trace_batch(0);
    assert_eq!(first.channels, vec![AnalogChannel::volts("rc.v_out")]);
    assert!(
        first.samples.len() > 15,
        "expected > 15 samples over 2 ms, got {}",
        first.samples.len()
    );

    // Row 0 is the t = 0 operating point. The model sees PA5 high at the first
    // boundary whose sample says so; the interval it integrates with the
    // source high starts at the boundary before, which is the edge in model
    // time.
    let v_out: Vec<(u64, f32)> = first
        .samples
        .iter()
        .map(|s| (s.time_ns, s.values[0]))
        .collect();
    let edge = v_out
        .iter()
        .rposition(|(_, v)| *v == 0.0)
        .expect("the node starts at 0 V");
    assert!(edge + 1 < v_out.len(), "the node never started charging");
    let edge_ns = v_out[edge].0;
    for pair in v_out[edge..].windows(2) {
        assert!(
            pair[1].1 >= pair[0].1,
            "v_out fell while PA5 was high: {:?} -> {:?}",
            pair[0],
            pair[1]
        );
    }
    let tau_ns = 1_000_000;
    let (_, at_tau) = *v_out
        .iter()
        .find(|(t, _)| *t == edge_ns + tau_ns)
        .unwrap_or_else(|| panic!("no sample at edge + tau in {v_out:?}"));
    let expected = 3.3 * (1.0 - (-1.0f64).exp());
    let error = (f64::from(at_tau) - expected).abs() / expected;
    println!(
        "{} samples; edge at {edge_ns} ns; v_out(edge + tau) = {at_tau} V vs {expected:.4} V ({:.3} % off)",
        v_out.len(),
        error * 100.0
    );
    assert!(
        error < 0.03,
        "v_out at one tau is {at_tau} V, expected {expected:.4} V ({:.2} % off)",
        error * 100.0
    );

    // The cursor contract: nothing new without a step, only new rows after one.
    let again = sim.analog_trace_batch(first.next_cursor);
    assert!(again.samples.is_empty(), "no step, no new samples");
    let last_ns = v_out.last().expect("samples").0;
    let half_ms_later = sim.machine.as_ref().expect("machine").total_cycles + CYCLES_PER_MS / 2;
    step_until(&mut sim, half_ms_later, 20_000);
    let second = sim.analog_trace_batch(first.next_cursor);
    assert!(
        !second.samples.is_empty(),
        "half a millisecond more must add samples"
    );
    assert!(
        second.samples.iter().all(|s| s.time_ns > last_ns),
        "the second read repeated old samples"
    );
    assert_eq!(
        second.next_cursor,
        first.next_cursor + second.samples.len() as u64
    );
    assert_eq!(second.dropped, 0);
}

/// `mock` needs no process and no file, so it runs in the browser too: its
/// static output reaches the input register the firmware samples.
#[test]
fn a_mock_model_routes_onto_a_gpio_input() {
    const MOCK_SYSTEM: &str = r#"
name: "wasm-blinky-mock"
chip: "stm32f401"
external_devices: []
cosim_models:
  - id: contact
    adapter: mock
    step_ns: 100000
    inputs: { led: board.gpio.pa5 }
    outputs: { contact: board.gpio_in.pc13 }
    config:
      outputs: { contact: true }
"#;
    let mut sim = build(MOCK_SYSTEM);
    assert!(sim.cosim.is_some());
    step_until(&mut sim, CYCLES_PER_MS, 20_000);
    // GPIOC IDR on an F401 is 0x40020810; bit 13 is PC13.
    let idr = sim
        .read_memory(0x4002_0810, 4)
        .unwrap_or_else(|_| panic!("GPIOC IDR is mapped"));
    assert_ne!(
        u32::from_le_bytes(idr.try_into().expect("4 bytes")) & (1 << 13),
        0,
        "the mock output never reached PC13"
    );
}

fn attach_error(system_yaml: &str) -> String {
    let mut sim = build(PLAIN_SYSTEM);
    sim.attach_cosim(&manifest(system_yaml))
        .expect_err("the browser must refuse this manifest")
}

#[test]
fn external_process_is_refused_with_a_browser_error() {
    let error = attach_error(
        r#"
name: "wasm-ext"
chip: "stm32f401"
cosim_models:
  - id: plant
    adapter: external_process
    model: ./models/plant.py
    step_ns: 100000
    inputs: { gpio: board.gpio.pa5 }
    outputs: {}
"#,
    );
    assert!(
        error.contains(
            "external_process co-simulation needs a native build; use adapter: analog in the browser"
        ),
        "unexpected error: {error}"
    );
    assert!(
        error.contains("'plant'"),
        "the error must name the model: {error}"
    );
}

#[test]
fn an_analog_netlist_file_is_refused_with_a_browser_error() {
    let error = attach_error(
        r#"
name: "wasm-netlist-file"
chip: "stm32f401"
cosim_models:
  - id: rc
    adapter: analog
    step_ns: 100000
    inputs: { gpio: board.gpio.pa5 }
    outputs: { v_out: board.analog.pa0_volts }
    config:
      netlist: ./rc.cir
      probes: { v_out: "v(out)" }
      sources: { gpio: Vgpio }
"#,
    );
    assert!(
        error.contains("the browser has no filesystem; put the netlist inline as netlist_text"),
        "unexpected error: {error}"
    );
    assert!(
        error.contains("'rc'"),
        "the error must name the model: {error}"
    );
}

#[test]
fn an_analog_model_on_ngspice_is_refused_with_a_browser_error() {
    let error = attach_error(
        r#"
name: "wasm-analog-solver"
chip: "stm32f401"
cosim_models:
  - id: rc
    adapter: analog
    step_ns: 100000
    inputs: { gpio: board.gpio.pa5 }
    outputs: { v_out: board.analog.pa0_volts }
    config:
      solver: ngspice
      netlist_text: "Vgpio in 0 dc 0\nR1 in out 1k\nC1 out 0 1u\n"
      probes: { v_out: "v(out)" }
      sources: { gpio: Vgpio }
"#,
    );
    assert!(
        error.contains(crate::cosim::ANALOG_SOLVER_IN_BROWSER) && error.contains("'rc'"),
        "unexpected error: {error}"
    );
}

/// With the host's ngspice callback the same model is accepted, and the host
/// page gets the translated `adapter: ngspice` entry and its deck to feed its
/// exchange; the netlist path matches the entry's `model`.
#[test]
fn an_analog_model_on_ngspice_is_translated_for_the_browser_callback() {
    let system = r#"
name: "wasm-analog-solver"
chip: "stm32f401"
cosim_models:
  - id: rc
    adapter: analog
    step_ns: 100000
    inputs: { gpio: board.gpio.pa5 }
    outputs: { v_out: board.analog.pa0_volts }
    config:
      solver: ngspice
      netlist_text: "Vgpio in 0 dc 0\nR1 in out 1k\nC1 out 0 1u\n"
      probes: { v_out: "v(out)" }
      sources: { gpio: Vgpio }
  - id: plain
    adapter: mock
    step_ns: 100000
    outputs: { level: board.gpio_in.pa1 }
    config: { outputs: { level: true } }
"#;
    let models = manifest(system).cosim_models;
    crate::cosim::check_browser_models(&models, true).unwrap();

    let json: serde_json::Value =
        serde_json::from_str(&crate::ngspice::analog_ngspice_decks_json(system).unwrap()).unwrap();
    let deck = json["netlists"]["rc.cir"].as_str().unwrap();
    assert!(deck.contains(".tran") && deck.contains(".end"), "{deck}");
    let translated = manifest(json["system_yaml"].as_str().unwrap()).cosim_models;
    assert_eq!(
        translated[0].adapter,
        labwired_config::CosimAdapter::Ngspice
    );
    assert_eq!(translated[0].model.as_deref(), Some("rc.cir"));
    assert!(translated[0].config.contains_key("input_sources"));
    assert_eq!(translated[1].adapter, labwired_config::CosimAdapter::Mock);
    crate::cosim::check_browser_models(&translated, true).unwrap();
}

/// Same rule as `labwired test`: a path that does not resolve refuses to start
/// rather than running a co-simulation whose pin never reached the firmware.
#[test]
fn an_unroutable_pad_is_a_constructor_error() {
    let error = attach_error(
        r#"
name: "wasm-bad-pad"
chip: "stm32f401"
cosim_models:
  - id: probe
    adapter: mock
    step_ns: 100000
    inputs: { led: board.gpio.pz9 }
    outputs: {}
    config:
      outputs: {}
"#,
    );
    assert!(
        error.contains("pad 'pz9' does not resolve"),
        "unexpected error: {error}"
    );
}

/// An ADC route is checked against the converter when the simulator is built:
/// a channel the ADC does not have, an ADC the chip does not have, and a
/// peripheral that is not an ADC are each refused by name instead of stepping
/// a model whose volts land nowhere.
#[test]
fn an_adc_route_the_chip_cannot_take_is_a_constructor_error() {
    for (path, detail) in [
        ("adc.adc1.99_volts", "has channels 0..=18"),
        ("adc.nope.0_volts", "no peripheral named 'nope'"),
        ("adc.uart2.0_volts", "'uart2' is not an ADC"),
    ] {
        let error = attach_error(&format!(
            r#"
name: "wasm-bad-adc"
chip: "stm32f401"
cosim_models:
  - id: probe
    adapter: mock
    step_ns: 100000
    inputs: {{}}
    outputs: {{ v: {path} }}
    config:
      outputs: {{ v: 1.65 }}
"#
        ));
        assert!(
            error.contains(path) && error.contains(detail),
            "{path}: unexpected error: {error}"
        );
    }
}

/// The zero-change guarantee. With no `cosim_models:` there is no session, and
/// `step_batch` retires exactly what a bare `Machine::advance` — the path it
/// took before co-simulation existed — retires, batch for batch.
#[test]
fn a_manifest_without_cosim_models_steps_exactly_as_before() {
    const BATCH: u32 = 25_000;
    const BATCHES: usize = 40;

    let mut sim = build(PLAIN_SYSTEM);
    assert!(sim.cosim.is_none(), "no cosim_models, no session");
    assert!(!sim
        .machine
        .as_ref()
        .expect("machine")
        .analog_trace_attached());

    // The pre-cosim construction and stepping, written out against core.
    let chip: ChipDescriptor = serde_yaml::from_str(CHIP_YAML).expect("chip");
    let plain = manifest(PLAIN_SYSTEM);
    let mut bus = labwired_core::bus::SystemBus::from_config(&chip, &plain).expect("bus");
    let console = ConsoleCapture::for_manifest(&plain);
    let reference_uart = console.heard_sink();
    bus.attach_host_console(console.tapped(), reference_uart.clone())
        .expect("console");
    let (cpu, _nvic) = configure_cortex_m(&mut bus);
    let boxed: Box<dyn Cpu> = Box::new(cpu);
    let mut reference = Machine::new(boxed, bus);
    reference
        .load_firmware(&labwired_loader::load_elf_bytes(FIRMWARE).expect("elf"))
        .expect("load");

    let mut sim_uart = Vec::new();
    for batch in 0..BATCHES {
        let executed = sim.step_batch(BATCH).unwrap_or_else(|_| panic!("step"));
        let before = reference.total_cycles;
        reference
            .advance(AdvanceRequest::run(Some(u64::from(BATCH))))
            .expect("reference advance");
        assert_eq!(
            u64::from(executed),
            reference.total_cycles - before,
            "batch {batch}: cycle count diverged"
        );
        let machine = sim.machine.as_ref().expect("machine");
        assert_eq!(
            machine.total_cycles, reference.total_cycles,
            "batch {batch}"
        );
        assert_eq!(
            machine.cpu.get_pc(),
            reference.cpu.get_pc(),
            "batch {batch}: PC"
        );
        sim_uart.extend(sim.drain_uart_output());
    }
    let reference_uart = reference_uart.lock().expect("uart").clone();
    assert!(
        String::from_utf8_lossy(&sim_uart).contains("LED ON"),
        "the run should reach the sketch loop: {:?}",
        String::from_utf8_lossy(&sim_uart)
    );
    assert_eq!(sim_uart, reference_uart, "UART bytes diverged");
}

/// `step_batch` throughput with and without the RC model, same batch size.
///
/// Ignored because a number is only meaningful from a release build:
///
/// ```text
/// cargo test -p labwired-wasm --release --lib cosim_tests::step_batch_throughput \
///     -- --ignored --nocapture
/// ```
#[test]
#[ignore = "throughput measurement; run in release with --ignored --nocapture"]
fn step_batch_throughput() {
    const BATCH: u32 = 100_000;
    const TOTAL_CYCLES: u64 = 84_000_000; // one simulated second at 84 MHz
    const ROUNDS: usize = 5;

    for (label, system) in [("no cosim", PLAIN_SYSTEM), ("rc model", RC_SYSTEM)] {
        let mut rates = Vec::with_capacity(ROUNDS);
        for _ in 0..ROUNDS {
            let mut sim = build(system);
            let mut cycles = 0u64;
            let start = std::time::Instant::now();
            while cycles < TOTAL_CYCLES {
                let executed = sim.step_batch(BATCH).unwrap_or_else(|_| panic!("step"));
                assert!(executed > 0, "{label}: step_batch made no progress");
                cycles += u64::from(executed);
            }
            rates.push(cycles as f64 / start.elapsed().as_secs_f64());
        }
        rates.sort_by(f64::total_cmp);
        println!(
            "step_batch({BATCH}) {label}: median {:.2} MIPS (min {:.2}, max {:.2}) over {ROUNDS} runs",
            rates[ROUNDS / 2] / 1e6,
            rates[0] / 1e6,
            rates[ROUNDS - 1] / 1e6,
        );
    }
}

// ── Set from outside: `set_cosim_signal` ────────────────────────────────────

/// A lab whose only model input is set from outside the engine. The source
/// puts the signal's volts on a pad node the ADC of PA0 converts.
const UI_SYSTEM: &str = r#"
name: "wasm-ui-signal"
chip: "stm32f401"
external_devices: []
cosim_models:
  - id: bench
    adapter: analog
    step_ns: 100000
    inputs: { level: ui.bench.level, ctl_touch: ui.touch.pressed }
    outputs: { v_pad: board.analog.pa0_volts }
    config:
      netlist_text: |
        Vbench in 0 dc 0
        R1 in pad 1k
        Stouch pad 0 ctl_touch ron=1k roff=1e12
      probes: { v_pad: "v(pad)" }
      sources: { level: Vbench }
"#;

#[test]
fn set_cosim_signal_types_the_number_by_the_input_it_feeds() {
    let mut sim = build(UI_SYSTEM);
    let signals = |sim: &WasmSimulator| sim.cosim.as_ref().expect("session").signals().clone();
    assert_eq!(
        signals(&sim).get("ui.touch.pressed"),
        Some(&CosimSignalValue::Bool(false)),
        "a ui input exists, released, before anything is set"
    );

    sim.set_cosim_signal_number("ui.touch.pressed", 1.0)
        .expect("a model reads ui.touch.pressed");
    sim.set_cosim_signal_number("ui.bench.level", 2.5)
        .expect("a model reads ui.bench.level");
    assert_eq!(
        signals(&sim).get("ui.touch.pressed"),
        Some(&CosimSignalValue::Bool(true)),
        "1 on a switch control is a press"
    );
    assert_eq!(
        signals(&sim).get("ui.bench.level"),
        Some(&CosimSignalValue::F64(2.5)),
        "a source takes the number as volts"
    );

    // The model reads both at its next step: 2.5 V through 1 k into 1 k.
    step_until(&mut sim, CYCLES_PER_MS, 20_000);
    let v_pad = sim
        .analog_trace_batch(0)
        .samples
        .last()
        .expect("samples")
        .values[0];
    assert!((f64::from(v_pad) - 1.25).abs() < 0.01, "v_pad = {v_pad} V");
}

#[test]
fn set_cosim_signal_refuses_what_it_cannot_deliver() {
    let mut sim = build(UI_SYSTEM);
    let typo = sim
        .set_cosim_signal_number("ui.touch.presed", 1.0)
        .expect_err("no model reads the typo");
    assert!(typo.contains("no model input reads it"), "{typo}");
    let board = sim
        .set_cosim_signal_number("board.gpio.pa5", 1.0)
        .expect_err("the machine owns board paths");
    assert!(board.contains("belongs to the machine"), "{board}");
    let nan = sim
        .set_cosim_signal_number("ui.bench.level", f64::NAN)
        .expect_err("NaN is not a level");
    assert!(nan.contains("not a finite number"), "{nan}");

    let mut plain = build(PLAIN_SYSTEM);
    let none = plain
        .set_cosim_signal_number("ui.touch.pressed", 1.0)
        .expect_err("no session, nothing to set");
    assert!(none.contains("declares no cosim_models"), "{none}");
}

/// The browser entry point runs real STM32 firmware through the INA219's I²C
/// registers. At power-on it observes CALIBRATION=0 and CURRENT=0; its actual
/// 16-bit I²C write programs CALIBRATION=4096, after which simulated current
/// and bus-voltage inputs become visible to firmware.
#[test]
fn ina219_calibration_reset_and_register_write_run_in_browser_backend() {
    let mut sim = WasmSimulator::new_from_config(
        INA219_SYSTEM,
        INA219_CHIP_YAML,
        INA219_FIRMWARE,
        JsValue::NULL,
    )
    .expect("INA219 firmware and system build in the browser backend");
    let mut uart = Vec::new();
    for _ in 0..20 {
        sim.step_batch(100_000).expect("browser step");
        uart.extend(sim.drain_uart_output());
        let text = String::from_utf8_lossy(&uart);
        if text.contains("Vbus_mV=3300 I_mA=0") {
            break;
        }
    }
    let startup = String::from_utf8_lossy(&uart);
    assert!(
        startup.contains("CAL_POR=0 CURRENT_POR=0 CAL=4096\n"),
        "firmware did not observe POR and program calibration over I²C: {startup:?}"
    );
    assert!(
        startup.contains("Vbus_mV=3300 I_mA=0"),
        "uncalibrated startup reading is absent: {startup:?}"
    );

    sim.set_input("current", 1.5)
        .expect("INA219 current input is attached");
    sim.set_input("bus_voltage", 12.0)
        .expect("INA219 bus voltage input is attached");
    for _ in 0..20 {
        sim.step_batch(100_000)
            .expect("browser step after stimulus");
        uart.extend(sim.drain_uart_output());
        if String::from_utf8_lossy(&uart).contains("Vbus_mV=12000 I_mA=1500") {
            break;
        }
    }
    let stimulated = String::from_utf8_lossy(&uart);
    assert!(
        stimulated.contains("Vbus_mV=12000 I_mA=1500"),
        "calibrated firmware did not report simulated inputs: {stimulated:?}"
    );
}

// ── Arduino Nano (ATmega328P) in the browser ───────────────────────────────

const AVR_CHIP_YAML: &str = include_str!("../../../configs/chips/atmega328p.yaml");
/// `Serial.println("nano-ok")` in `setup()`, then blinks PB5 (D13) every 1 ms
/// and prints a `.` per loop.
const NANO_FIRMWARE: &[u8] = include_bytes!("../../../tests/fixtures/avr/arduino-nano-blinky.elf");
/// 16 MHz.
const NANO_CYCLES_PER_MS: u64 = 16_000;

fn build_nano(system_yaml: &str) -> WasmSimulator {
    WasmSimulator::new_from_config(system_yaml, AVR_CHIP_YAML, NANO_FIRMWARE, JsValue::NULL)
        .unwrap_or_else(|_| panic!("Nano simulator builds from:\n{system_yaml}"))
}

/// The Nano's `Serial` goes through USART0 on the AVR core, not a bus UART, so
/// the Serial pane only hears it if the constructor hands the CPU the sink
/// `drain_uart_output` drains.
#[test]
fn avr_serial_output_reaches_drain_uart_output() {
    let mut sim = build_nano("name: \"wasm-nano\"\nchip: \"atmega328p\"\nexternal_devices: []\n");
    let mut heard = Vec::new();
    for _ in 0..200 {
        sim.step_batch(20_000).unwrap_or_else(|_| panic!("step"));
        heard.extend(sim.drain_uart_output());
        if String::from_utf8_lossy(&heard).contains("nano-ok") {
            break;
        }
    }
    let text = String::from_utf8_lossy(&heard);
    assert!(
        text.contains("nano-ok"),
        "Serial.println never reached the pane: {text:?}"
    );
    assert!(
        sim.drain_uart_output().len() < heard.len(),
        "drain hands each byte over once"
    );
}

/// The Nano steps through the same co-simulation advance as the ARM boards:
/// the blink level on PB5 reaches the model, and a signal set from outside
/// reaches PD2 through the ATmega's input thresholds.
#[test]
fn an_avr_lab_steps_its_models_in_the_browser() {
    const NANO_BENCH: &str = r#"
name: "wasm-nano-bench"
chip: "atmega328p"
external_devices: []
cosim_models:
  - id: bench
    adapter: analog
    step_ns: 100000
    inputs: { level: ui.bench.level, led: board.gpio.pb5 }
    outputs: { in_pd2: board.gpio_in.pd2 }
    config:
      vdd: 5.0
      netlist_text: |
        Vbench in 0 dc 0
        R1 in pad 1k
        R2 pad 0 1meg
      probes: { in_pd2: "v(pad)" }
      sources: { level: Vbench }
"#;
    let mut sim = build_nano(NANO_BENCH);
    assert!(sim.cosim.is_some(), "an AVR lab builds a session");
    // PIND as the bus-side PORTD window holds it.
    let pind = |sim: &WasmSimulator| {
        sim.read_memory(0x0001_0029, 1)
            .unwrap_or_else(|_| panic!("PORTD window is mapped"))[0]
    };

    let mut saw_led = [false, false];
    while sim.machine.as_ref().expect("machine").total_cycles < 20 * NANO_CYCLES_PER_MS {
        sim.step_batch(4_000).unwrap_or_else(|_| panic!("step"));
        if let Some(CosimSignalValue::Bool(level)) = sim
            .cosim
            .as_ref()
            .expect("session")
            .signals()
            .get("board.gpio.pb5")
        {
            saw_led[usize::from(*level)] = true;
        }
    }
    assert_eq!(saw_led, [true, true], "the model saw PB5 blink");
    assert_eq!(pind(&sim) & 0x04, 0, "PD2 reads low with the bench at 0 V");

    sim.set_cosim_signal_number("ui.bench.level", 5.0)
        .expect("a model reads ui.bench.level");
    let target = sim.machine.as_ref().expect("machine").total_cycles + NANO_CYCLES_PER_MS;
    step_until(&mut sim, target, 4_000);
    assert_eq!(pind(&sim) & 0x04, 0x04, "5 V on the pad reads high on PD2");
}

// ── Capacitive touch lab throughput ────────────────────────────────────────

/// The capacitive touch lab exactly as the playground ships it: an Arduino Nano
/// running CapacitiveSensor against the lab's own `cosim_models` block, whose
/// 1 us step puts a model boundary every 16 AVR cycles.
const TOUCH_LAB_SYSTEM: &str = include_str!("../../../examples/capacitive-touch-lab/system.yaml");
const TOUCH_LAB_FIRMWARE: &[u8] =
    include_bytes!("../../../tests/fixtures/avr/capacitive-touch-lab.elf");

/// `step_batch` throughput of the touch lab, with and without its circuit.
///
/// One simulated second per round; the pad is pressed half-way through, as in
/// the lab's `test.yaml`, so both the released and the pressed waveform are in
/// the number. Ignored because a number is only meaningful from a release
/// build:
///
/// ```text
/// cargo test -p labwired-wasm --release --lib cosim_tests::touch_lab_step_batch_throughput \
///     -- --ignored --nocapture
/// ```
#[test]
#[ignore = "throughput measurement; run in release with --ignored --nocapture"]
fn touch_lab_step_batch_throughput() {
    const BATCH: u32 = 100_000;
    const TOTAL_CYCLES: u64 = 16_000_000; // one simulated second at 16 MHz
    const ROUNDS: usize = 3;

    let mut plain: serde_yaml::Value =
        serde_yaml::from_str(TOUCH_LAB_SYSTEM).expect("parse the touch lab manifest");
    plain
        .as_mapping_mut()
        .expect("manifest is a mapping")
        .remove("cosim_models");
    let plain = serde_yaml::to_string(&plain).expect("re-serialise the manifest");

    for (label, system) in [
        ("no cosim", plain.as_str()),
        ("touch lab", TOUCH_LAB_SYSTEM),
    ] {
        let mut rates = Vec::with_capacity(ROUNDS);
        for round in 0..ROUNDS {
            if let Ok(load) = std::fs::read_to_string("/proc/loadavg") {
                println!("touch lab {label} round {round}: load {}", load.trim());
            }
            let mut sim = WasmSimulator::new_from_config(
                system,
                AVR_CHIP_YAML,
                TOUCH_LAB_FIRMWARE,
                JsValue::NULL,
            )
            .unwrap_or_else(|_| panic!("{label}: the touch lab builds"));
            let has_circuit = sim.cosim.is_some();
            let mut cycles = 0u64;
            let mut pressed = false;
            let start = std::time::Instant::now();
            while cycles < TOTAL_CYCLES {
                if has_circuit && !pressed && cycles >= TOTAL_CYCLES / 2 {
                    sim.set_cosim_signal_number("ui.touch.pressed", 1.0)
                        .expect("the circuit reads ui.touch.pressed");
                    pressed = true;
                }
                let executed = sim.step_batch(BATCH).unwrap_or_else(|_| panic!("step"));
                assert!(executed > 0, "{label}: step_batch made no progress");
                cycles += u64::from(executed);
            }
            rates.push(cycles as f64 / start.elapsed().as_secs_f64());
            let _ = sim.drain_uart_output();
        }
        rates.sort_by(f64::total_cmp);
        println!(
            "touch lab step_batch({BATCH}) {label}: median {:.2} Mcycles/s ({:.3}x real time; \
             min {:.2}, max {:.2}) over {ROUNDS} runs",
            rates[ROUNDS / 2] / 1e6,
            rates[ROUNDS / 2] / 16e6,
            rates[0] / 1e6,
            rates[ROUNDS - 1] / 1e6,
        );
    }
}

// ── Op-amp, comparator, zener and dependent sources in the browser engine ──

/// The manifest `scripts/test_browser_analog_macros.mjs` also runs, through the
/// wasm-pack build. Both compare against the same `native.json`, so between
/// them they say that the browser computes these circuits bit-for-bit as the
/// native engine does (at the `f32` the scope panel is handed).
const MACROS_SYSTEM: &str = include_str!("../tests/fixtures/analog-macros/system.yaml");

/// Cycle budget of each `step_batch` call, and how many: 40 × 50 µs = 2 ms of
/// firmware time at 84 MHz. The Node gate uses the same two numbers.
const MACROS_BATCH_CYCLES: u32 = 4_200;
const MACROS_BATCHES: usize = 40;

/// The trace as the committed JSON spells it: channel names, then one row per
/// sample of `[time_ns, value bits as 8 hex digits, ...]`. Bits, not decimals,
/// because the claim is identity.
fn macros_trace_json(sim: &mut WasmSimulator) -> serde_json::Value {
    for _ in 0..MACROS_BATCHES {
        sim.step_batch(MACROS_BATCH_CYCLES)
            .unwrap_or_else(|_| panic!("step_batch failed"));
    }
    let batch = sim.analog_trace_batch(0);
    let channels: Vec<String> = batch.channels.iter().map(|c| c.name.clone()).collect();
    let rows: Vec<serde_json::Value> = batch
        .samples
        .iter()
        .map(|sample| {
            let mut row = vec![serde_json::json!(sample.time_ns)];
            row.extend(
                sample
                    .values
                    .iter()
                    .map(|v| serde_json::json!(format!("{:08x}", v.to_bits()))),
            );
            serde_json::Value::Array(row)
        })
        .collect();
    serde_json::json!({ "channels": channels, "rows": rows })
}

#[test]
fn analog_macros_run_in_the_browser_engine_as_committed() {
    let mut sim = build(MACROS_SYSTEM);
    let trace = macros_trace_json(&mut sim);
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/analog-macros/native.json");
    if std::env::var_os("LABWIRED_REGEN_ANALOG_MACROS").is_some() {
        std::fs::write(&path, serde_json::to_string_pretty(&trace).unwrap() + "\n")
            .expect("write native.json");
    }

    // Physics first, so the committed file cannot be a faithful record of a
    // broken circuit.
    let channels: Vec<&str> = trace["channels"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c.as_str().unwrap())
        .collect();
    assert_eq!(
        channels,
        [
            "macros.v_g",
            "macros.v(aout)",
            "macros.v(k)",
            "macros.v(cout)",
            "macros.v(e)",
            "macros.i(E1)"
        ]
    );
    let rows = trace["rows"].as_array().unwrap();
    assert!(
        rows.len() > 390,
        "{} samples over 2 ms of 5 µs steps",
        rows.len()
    );
    let column = |index: usize| -> Vec<f32> {
        rows.iter()
            .map(|row| {
                f32::from_bits(u32::from_str_radix(row[index].as_str().unwrap(), 16).unwrap())
            })
            .collect()
    };
    let max = |v: &[f32]| v.iter().cloned().fold(f32::MIN, f32::max);
    let min = |v: &[f32]| v.iter().cloned().fold(f32::MAX, f32::min);
    // LM358 at gain −10 on ±12 V: clips at 12 − 1.5 = 10.5 V (less ROUT's
    // divider into 10 k), swings to −12 V less its load, and passes through
    // the linear region in between.
    let aout = column(2);
    assert!(
        max(&aout) > 10.3 && max(&aout) < 10.55,
        "aout max {}",
        max(&aout)
    );
    assert!(min(&aout) < -11.0, "aout min {}", min(&aout));
    // 1N4733A from a 9 V ramp through 100 Ω regulates near 5 V.
    let k = column(3);
    assert!(max(&k) > 4.9 && max(&k) < 5.2, "zener max {}", max(&k));
    // The Schmitt trigger switches rail to rail, more than once.
    let cout = column(4);
    let edges = cout
        .windows(2)
        .filter(|w| (w[0] > 2.5) != (w[1] > 2.5))
        .count();
    assert!(edges >= 4, "comparator switched {edges} times");
    assert!(max(&cout) > 4.5 && min(&cout) < 0.1);
    // E1 doubles the 1.2 V sine; its branch current feeds 1 kΩ.
    let e = column(5);
    assert!((max(&e) - 2.4).abs() < 0.01, "E1 max {}", max(&e));

    let committed: serde_json::Value =
        serde_json::from_str(include_str!("../tests/fixtures/analog-macros/native.json"))
            .expect("native.json parses");
    assert!(
        trace == committed,
        "the native engine no longer reproduces tests/fixtures/analog-macros/native.json; \
         if the change is deliberate, regenerate it with LABWIRED_REGEN_ANALOG_MACROS=1 and \
         say why in the commit — the browser gate compares against the same file"
    );
}

// ── Regulators and the supply-aware MCU in the browser engine ──

/// The board `scripts/test_browser_analog_macros.mjs` also runs through the
/// wasm-pack build: an F401 powered by an AMS1117-3.3 whose input sags twice,
/// plus a buck and an LM317 on the same input. Both compare against the same
/// `analog-regulator/native.json`.
const REGULATOR_SYSTEM: &str = include_str!("../tests/fixtures/analog-regulator/system.yaml");
const BOOTLOG_FIRMWARE: &[u8] =
    include_bytes!("../../../tests/fixtures/stm32f401-supply-bootlog.elf");

/// 40 × 21 000 cycles = 10 ms at 84 MHz. The Node gate uses the same numbers.
const REGULATOR_BATCH_CYCLES: u32 = 21_000;
const REGULATOR_BATCHES: usize = 40;

/// The F401 descriptor with the board's BOR_LEV option byte at level 3. The
/// Node gate makes the same one-line edit.
fn bor3_chip_yaml() -> String {
    let edited = CHIP_YAML.replacen(
        "supply_monitor:\n",
        "supply_monitor:\n  bor_level: bor3\n",
        1,
    );
    assert_ne!(
        edited, CHIP_YAML,
        "stm32f401.yaml declares a supply_monitor"
    );
    edited
}

/// The run as the committed JSON spells it: the analog trace in bits, the
/// supervisor's held/running state after every batch, its final status, and
/// the boot log the firmware wrote (boots, then RCC_CSR at each boot).
fn regulator_run_json(sim: &mut WasmSimulator) -> serde_json::Value {
    let mut held = String::new();
    for _ in 0..REGULATOR_BATCHES {
        sim.step_batch(REGULATOR_BATCH_CYCLES)
            .unwrap_or_else(|_| panic!("step_batch failed"));
        let status = sim.machine.as_ref().expect("machine").supply_status();
        held.push(if status.held_in_reset { 'H' } else { 'R' });
    }
    let batch = sim.analog_trace_batch(0);
    let channels: Vec<String> = batch.channels.iter().map(|c| c.name.clone()).collect();
    let rows: Vec<serde_json::Value> = batch
        .samples
        .iter()
        .map(|sample| {
            let mut row = vec![serde_json::json!(sample.time_ns)];
            row.extend(
                sample
                    .values
                    .iter()
                    .map(|v| serde_json::json!(format!("{:08x}", v.to_bits()))),
            );
            serde_json::Value::Array(row)
        })
        .collect();
    let status = sim.machine.as_ref().expect("machine").supply_status();
    let log = sim
        .read_memory(0x2000_0000, 0x30)
        .unwrap_or_else(|_| panic!("read boot log"));
    let word = |i: usize| u32::from_le_bytes(log[4 * i..4 * i + 4].try_into().unwrap());
    let boots = if word(0) == 0xB007_C0DE { word(1) } else { 0 };
    let causes: Vec<String> = (0..boots.min(8) as usize)
        .map(|i| format!("{:08x}", word(4 + i)))
        .collect();
    serde_json::json!({
        "channels": channels,
        "rows": rows,
        "held": held,
        "supply": {
            "power_on_resets": status.power_on_resets,
            "brown_out_resets": status.brown_out_resets,
            "last_cause": status.last_cause.map(|c| c.as_str()),
            "held_in_reset": status.held_in_reset,
        },
        "boots": boots,
        "causes": causes,
    })
}

#[test]
fn regulated_supply_runs_in_the_browser_engine_as_committed() {
    let chip = bor3_chip_yaml();
    let mut sim =
        WasmSimulator::new_from_config(REGULATOR_SYSTEM, &chip, BOOTLOG_FIRMWARE, JsValue::NULL)
            .unwrap_or_else(|_| panic!("regulator board builds"));
    let run = regulator_run_json(&mut sim);
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/analog-regulator/native.json");
    if std::env::var_os("LABWIRED_REGEN_ANALOG_REGULATOR").is_some() {
        std::fs::write(&path, serde_json::to_string_pretty(&run).unwrap() + "\n")
            .expect("write native.json");
    }

    // Physics and firmware first, so the committed file cannot be a faithful
    // record of a broken board.
    let channels: Vec<&str> = run["channels"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c.as_str().unwrap())
        .collect();
    assert_eq!(
        channels,
        [
            "power.vdd",
            "power.v(in2)",
            "power.v(b5)",
            "power.v(l5)",
            "power.i(Vin)"
        ]
    );
    let rows = run["rows"].as_array().unwrap();
    assert!(
        rows.len() >= 1990,
        "{} samples over 10 ms of 5 µs steps",
        rows.len()
    );
    let column = |index: usize| -> Vec<f32> {
        rows.iter()
            .map(|row| {
                f32::from_bits(u32::from_str_radix(row[index].as_str().unwrap(), 16).unwrap())
            })
            .collect()
    };
    let max = |v: &[f32]| v.iter().cloned().fold(f32::MIN, f32::max);
    let min = |v: &[f32]| v.iter().cloned().fold(f32::MAX, f32::min);
    let vdd = column(1);
    assert!((max(&vdd) - 3.3).abs() < 0.01, "vdd max {}", max(&vdd));
    assert!(
        min(&vdd) < 1.68,
        "the collapse must go under PDR: {}",
        min(&vdd)
    );
    let buck = column(3);
    assert!(
        (max(&buck) - 5.0).abs() < 0.02,
        "MP1584 at 5 V: {}",
        max(&buck)
    );
    let lm317 = column(4);
    let expected = 1.25 * (1.0 + 720.0 / 240.0) + 50e-6 * 720.0;
    assert!(
        (max(&lm317) - expected as f32).abs() < 0.02,
        "LM317 at {expected} V: {}",
        max(&lm317)
    );
    assert_eq!(run["boots"], 3, "POR, then BOR, then POR");
    assert_eq!(
        run["causes"],
        serde_json::json!(["0e000000", "06000000", "0e000000"]),
        "RCC_CSR at each boot, as the firmware read it"
    );
    assert_eq!(run["supply"]["power_on_resets"], 2);
    assert_eq!(run["supply"]["brown_out_resets"], 1);
    let held = run["held"].as_str().unwrap();
    assert!(
        held.contains('H') && held.ends_with('R'),
        "held pattern {held}"
    );

    let committed: serde_json::Value = serde_json::from_str(include_str!(
        "../tests/fixtures/analog-regulator/native.json"
    ))
    .expect("native.json parses");
    assert!(
        run == committed,
        "the native engine no longer reproduces tests/fixtures/analog-regulator/native.json; \
         if the change is deliberate, regenerate it with LABWIRED_REGEN_ANALOG_REGULATOR=1 and \
         say why in the commit — the browser gate compares against the same file"
    );
}

#[test]
fn ngspice_callback_contract_preserves_boolean_and_numeric_signals() {
    use labwired_core::cosim::{CosimSignalValue, CosimSignals, CosimStep};
    let mut inputs = CosimSignals::new();
    inputs.insert("gate".into(), CosimSignalValue::Bool(true));
    inputs.insert("drive".into(), CosimSignalValue::F64(1.5));
    let request = crate::ngspice::request_json(
        "plant",
        &CosimStep {
            time_ns: 100,
            dt_ns: 20,
            inputs,
        },
    )
    .unwrap();
    let value: serde_json::Value = serde_json::from_str(&request).unwrap();
    assert_eq!(value["model_id"], "plant");
    assert_eq!(value["time_ns"], 100);
    assert_eq!(value["inputs"]["gate"], true);
    assert_eq!(value["inputs"]["drive"], 1.5);
    let result = crate::ngspice::parse_response("plant", r#"{"voltage":2.5,"high":true}"#).unwrap();
    assert_eq!(result.outputs["voltage"], CosimSignalValue::F64(2.5));
    assert_eq!(result.outputs["high"], CosimSignalValue::Bool(true));
    assert!(crate::ngspice::parse_response("plant", r#"{"voltage":"bad"}"#).is_err());
}

#[test]
fn failed_cosim_model_prevents_further_firmware_advance() {
    use labwired_core::cosim::{CosimAdapter, CosimSession, CosimStep, CosimStepResult};
    use labwired_core::{SimResult, SimulationError};
    struct Failure;
    impl CosimAdapter for Failure {
        fn step(&mut self, _: CosimStep) -> SimResult<CosimStepResult> {
            Err(SimulationError::Other("solver stopped".into()))
        }
    }
    let mut sim = build(PLAIN_SYSTEM);
    let manifest = manifest(
        r#"
name: failure
chip: stm32f401
cosim_models:
  - id: circuit
    adapter: ngspice
    model: model.cir
    step_ns: 1000
"#,
    );
    let bus = &sim.machine.as_ref().unwrap().bus;
    sim.cosim =
        CosimSession::new_with_factory(&manifest.cosim_models, bus, |_| Ok(Box::new(Failure)))
            .unwrap();
    assert!(sim
        .advance_machine(AdvanceRequest::run(Some(10000)))
        .is_err());
    let stopped_at = sim.machine.as_ref().unwrap().total_cycles;
    assert!(sim.advance_machine(AdvanceRequest::single()).is_err());
    assert_eq!(sim.machine.as_ref().unwrap().total_cycles, stopped_at);
}

#[test]
fn ngspice_callback_rejects_missing_routed_outputs() {
    let result = crate::ngspice::parse_response("plant", "{}").unwrap();
    let error = crate::ngspice::require_outputs("plant", &result, &["v_out".into()]).unwrap_err();
    assert!(error.contains("plant") && error.contains("v_out"));
}

#[test]
fn browser_ngspice_rejects_legacy_routes_until_they_are_bound() {
    let config = manifest(
        r#"
name: legacy
chip: stm32f401
cosim_models:
  - id: plant
    adapter: ngspice
    model: rc.cir
    inputs: {duty: 'pwm.duty:pwm/0/a'}
    outputs: {voltage_mv: 'adc.input_mv:adc/0'}
"#,
    );
    let error = crate::cosim::check_browser_models(&config.cosim_models, true).unwrap_err();
    assert!(error.contains("plant") && error.contains("pwm.duty"));
    for route in ["gpio.pad:gpio/1", "gpio.input:gpio/1"] {
        let mut model = config.cosim_models[0].clone();
        model.inputs.clear();
        model.outputs.clear();
        model.inputs.insert("signal".into(), route.into());
        let error = crate::cosim::check_browser_models(&[model], true).unwrap_err();
        assert!(error.contains(route), "{error}");
    }
}

#[test]
fn browser_rejects_zero_cosim_period_before_building_a_session() {
    let config = manifest(
        r#"
name: zero
chip: stm32f401
cosim_models:
  - id: plant
    adapter: ngspice
    model: rc.cir
    step_ns: 0
"#,
    );
    let error = crate::cosim::check_browser_models(&config.cosim_models, true).unwrap_err();
    assert!(error.contains("plant") && error.contains("step_ns"));
}

#[test]
fn esp32_aids_does_not_enable_jit_when_cosim_is_active() {
    let mut sim = build(PLAIN_SYSTEM);
    let cfg = manifest(
        r#"
name: mock
chip: stm32f401
cosim_models:
  - id: m
    adapter: mock
    step_ns: 1000
    config: { outputs: { value: 1 } }
"#,
    );
    sim.attach_cosim(&cfg).unwrap();
    sim.esp32_ipi = Some(crate::Esp32IpiBridge::default());
    sim.jit_browser_enabled = true;
    sim.step_with_esp32_aids(1).unwrap();
    assert!(
        sim.jit_browser_cache.is_none(),
        "co-simulation must bypass the independent JIT execution path"
    );
}

#[test]
fn ngspice_routing_error_stops_firmware() {
    use labwired_core::cosim::{
        CosimAdapter, CosimSession, CosimSignals, CosimStep, CosimStepResult,
    };
    use labwired_core::SimResult;
    struct Voltage;
    impl CosimAdapter for Voltage {
        fn step(&mut self, _: CosimStep) -> SimResult<CosimStepResult> {
            let mut outputs = CosimSignals::new();
            outputs.insert("v".into(), CosimSignalValue::F64(1.0));
            Ok(CosimStepResult { outputs })
        }
    }
    let chip = CHIP_YAML.replace("gpio_input_thresholds:\n  vil: 0.3\n  vih: 0.7\n", "");
    let mut sim =
        WasmSimulator::new_from_config(PLAIN_SYSTEM, &chip, FIRMWARE, JsValue::NULL).unwrap();
    let config = manifest(
        r#"
name: route
chip: stm32f401
cosim_models:
  - id: plant
    adapter: ngspice
    model: rc.cir
    step_ns: 1000
    outputs: {v: board.gpio_in.pa5}
"#,
    );
    let bus = &sim.machine.as_ref().unwrap().bus;
    let session =
        CosimSession::new_with_factory(&config.cosim_models, bus, |_| Ok(Box::new(Voltage)))
            .unwrap()
            .unwrap();
    assert!(session.binding_errors().is_empty());
    sim.cosim = Some(session);
    assert!(sim
        .advance_machine(AdvanceRequest::run(Some(10000)))
        .is_err());
    let stopped = sim.machine.as_ref().unwrap().total_cycles;
    assert!(sim.advance_machine(AdvanceRequest::single()).is_err());
    assert_eq!(sim.machine.as_ref().unwrap().total_cycles, stopped);
}

#[test]
fn ngspice_scope_records_routed_voltage_with_correct_units() {
    use labwired_core::cosim::{AnalogTraceRegistry, CosimSignals};
    let config = manifest(
        r#"
name: trace
chip: stm32f401
cosim_models:
  - id: plant
    adapter: ngspice
    model: rc.cir
    outputs: {v_out: board.analog.pa0_volts, digital: board.gpio_in.pa1}
"#,
    );
    let registry = AnalogTraceRegistry::new();
    let mut trace = crate::ngspice::NgspiceTrace::new(&config.cosim_models[0]);
    trace.attach(&registry.handle(), "plant.");
    let mut outputs = CosimSignals::new();
    outputs.insert("v_out".into(), CosimSignalValue::F64(2.086));
    outputs.insert("digital".into(), CosimSignalValue::Bool(true));
    trace.record(1000000, &outputs).unwrap();
    let batch = registry.snapshot(0);
    assert_eq!(batch.channels, vec![AnalogChannel::volts("plant.v_out")]);
    assert_eq!(batch.samples.len(), 1);
    assert_eq!(batch.samples[0].time_ns, 1000000);
    assert!((batch.samples[0].values[0] - 2.086).abs() < 1e-5);
}

#[test]
fn ngspice_scope_can_trace_explicit_scope_only_voltages() {
    use labwired_core::cosim::{AnalogTraceRegistry, CosimSignals};
    let config = manifest(
        r#"
name: trace
chip: stm32f401
cosim_models:
  - id: plant
    adapter: ngspice
    model: rc.cir
    outputs: {probe: scope.internal}
    config: {trace_volts: [probe]}
"#,
    );
    let registry = AnalogTraceRegistry::new();
    let mut trace = crate::ngspice::NgspiceTrace::new(&config.cosim_models[0]);
    trace.attach(&registry.handle(), "plant.");
    let mut outputs = CosimSignals::new();
    outputs.insert("probe".into(), CosimSignalValue::F64(1.25));
    trace.record(10, &outputs).unwrap();
    assert_eq!(
        registry.channels(),
        vec![AnalogChannel::volts("plant.probe")]
    );
    assert_eq!(registry.snapshot(0).samples[0].values[0], 1.25);
}

#[test]
fn ngspice_scope_records_trace_amps_and_trace_volts_with_distinct_units() {
    use labwired_core::cosim::{AnalogTraceRegistry, CosimSignals};
    let config = manifest(
        r#"
name: trace-amps
chip: stm32f401
cosim_models:
  - id: plant
    adapter: ngspice
    model: rail.cir
    outputs: {v_rail: power.rail, i_load: power.current}
    config:
      output_nodes:
        v_rail: {node: rail, scale: 1, offset: 0}
        i_load: {node: Vsense1#branch, scale: 1, offset: 0}
      trace_volts: [v_rail]
      trace_amps: [i_load]
"#,
    );
    crate::cosim::check_browser_models(&config.cosim_models, true).unwrap();
    let registry = AnalogTraceRegistry::new();
    let mut trace = crate::ngspice::NgspiceTrace::new(&config.cosim_models[0]);
    trace.attach(&registry.handle(), "plant.");
    let mut outputs = CosimSignals::new();
    outputs.insert("v_rail".into(), CosimSignalValue::F64(7.4));
    outputs.insert("i_load".into(), CosimSignalValue::F64(0.35));
    trace.record(500_000, &outputs).unwrap();
    assert_eq!(
        registry.channels(),
        vec![
            AnalogChannel::amps("plant.i_load"),
            AnalogChannel::volts("plant.v_rail"),
        ]
    );
    let sample = &registry.snapshot(0).samples[0];
    assert!((sample.values[0] - 0.35).abs() < 1e-6);
    assert!((sample.values[1] - 7.4).abs() < 1e-5);
}

#[test]
fn browser_ngspice_enforces_trace_amps_and_branch_vector_contract() {
    for (yaml, needle) in [
        (
            r#"
name: bad-amps-node
chip: stm32f401
cosim_models:
  - id: plant
    adapter: ngspice
    model: rail.cir
    outputs: {i_load: power.current}
    config:
      output_nodes: {i_load: {node: rail, scale: 1, offset: 0}}
      trace_amps: [i_load]
"#,
            "branch vector",
        ),
        (
            r#"
name: bad-volts-branch
chip: stm32f401
cosim_models:
  - id: plant
    adapter: ngspice
    model: rail.cir
    outputs: {v_rail: power.rail}
    config:
      output_nodes: {v_rail: {node: Vsense1#branch, scale: 1, offset: 0}}
      trace_volts: [v_rail]
"#,
            "voltage outputs cannot read a branch vector",
        ),
        (
            r#"
name: bad-overlap
chip: stm32f401
cosim_models:
  - id: plant
    adapter: ngspice
    model: rail.cir
    outputs: {both: power.both}
    config:
      output_nodes: {both: {node: Vsense1#branch, scale: 1, offset: 0}}
      trace_volts: [both]
      trace_amps: [both]
"#,
            "cannot be both volts and amps",
        ),
        (
            r#"
name: bad-volts-threshold
chip: stm32f401
cosim_models:
  - id: plant
    adapter: ngspice
    model: rail.cir
    outputs: {v_rail: board.analog.pa0_volts}
    config:
      output_nodes: {v_rail: {node: rail, scale: 1, offset: 0, threshold: 1.5}}
"#,
            "voltage outputs cannot declare a threshold",
        ),
        (
            r#"
name: bad-whitespace-amps
chip: stm32f401
cosim_models:
  - id: plant
    adapter: ngspice
    model: rail.cir
    outputs: {i_load: power.current}
    config:
      output_nodes: {i_load: {node: Vsense1#branch, scale: 1, offset: 0}}
      trace_amps: ["  "]
"#,
            "config.trace_amps must be a list of output names",
        ),
        (
            r#"
name: missing-output-nodes
chip: stm32f401
cosim_models:
  - id: plant
    adapter: ngspice
    model: rail.cir
    outputs: {i_load: power.current}
    config:
      trace_amps: [i_load]
"#,
            "config.output_nodes must be a mapping",
        ),
        (
            r#"
name: missing-input-sources
chip: stm32f401
cosim_models:
  - id: plant
    adapter: ngspice
    model: rail.cir
    inputs: {r_load: power.load}
    outputs: {i_load: power.current}
    config:
      output_nodes: {i_load: {node: Vsense1#branch, scale: 1, offset: 0}}
      trace_amps: [i_load]
"#,
            "config.input_sources.r_load is required",
        ),
    ] {
        let cfg = manifest(yaml);
        let err = crate::cosim::check_browser_models(&cfg.cosim_models, true).unwrap_err();
        assert!(err.contains(needle), "expected '{needle}' in: {err}");
    }

    // Duplicate trace_amps names deduplicate cleanly on browser validation.
    let dup = manifest(
        r#"
name: dup-amps
chip: stm32f401
cosim_models:
  - id: plant
    adapter: ngspice
    model: rail.cir
    outputs: {v_rail: power.rail, i_load: power.current}
    config:
      output_nodes:
        v_rail: {node: rail, scale: 1, offset: 0}
        i_load: {node: Vsense1#branch, scale: 1, offset: 0}
      trace_volts: [v_rail, v_rail]
      trace_amps: [i_load, i_load]
"#,
    );
    crate::cosim::check_browser_models(&dup.cosim_models, true).unwrap();
}

#[test]
fn browser_flex_ngspice_callback_contract_delivers_typed_volts_and_amps() {
    use labwired_core::cosim::{
        AnalogTraceHandle, CosimAdapter, CosimSignalValue, CosimStep, CosimStepResult,
    };
    use labwired_core::flex::FlexRuntime;
    use labwired_core::{SimResult, SimulationError};

    struct CallbackHarness {
        model_id: String,
        expected: Vec<String>,
        trace: crate::ngspice::NgspiceTrace,
    }
    impl CosimAdapter for CallbackHarness {
        fn step(&mut self, step: CosimStep) -> SimResult<CosimStepResult> {
            let r = match step.inputs.get("r_load") {
                Some(CosimSignalValue::F64(v)) => *v,
                _ => 100.0,
            };
            let json = format!(r#"{{"v_rail": 7.4, "i_load": {}}}"#, 7.4 / r);
            let result = crate::ngspice::parse_response(&self.model_id, &json)
                .map_err(SimulationError::Other)?;
            crate::ngspice::require_outputs(&self.model_id, &result, &self.expected)
                .map_err(SimulationError::Other)?;
            self.trace
                .record(step.time_ns, &result.outputs)
                .map_err(SimulationError::Other)?;
            Ok(result)
        }
        fn attach_analog_trace(&mut self, handle: &AnalogTraceHandle, prefix: &str) {
            self.trace.attach(handle, prefix);
        }
    }

    let yaml = r#"
schema_version: 1
name: browser-flex-ngspice-trace-amps
ports:
  - { name: power.load, signal: power.load, access: write, kind: number, unit: ohm, initial: 100 }
  - { name: power.rail, signal: power.rail, access: read, kind: number, unit: V }
  - { name: power.current, signal: power.current, access: read, kind: number, unit: A }
cosim_models:
  - id: plant
    adapter: ngspice
    model: ./rail.cir
    step_ns: 500000
    inputs: { r_load: power.load }
    outputs: { v_rail: power.rail, i_load: power.current }
    config:
      input_sources:
        r_load: { element: Rload1, scale: 1, offset: 0, default_value: 100 }
      output_nodes:
        v_rail: { node: rail, scale: 1, offset: 0 }
        i_load: { node: Vsense1#branch, scale: 1, offset: 0 }
      trace_volts: [v_rail]
      trace_amps: [i_load]
"#;

    let build_browser = |manifest_yaml: &str| {
        FlexRuntime::from_yaml_with_factory(manifest_yaml, |cfg| {
            let expected =
                crate::ngspice::validate_browser_config(cfg).map_err(SimulationError::Other)?;
            Ok(Box::new(CallbackHarness {
                model_id: cfg.id.clone(),
                expected,
                trace: crate::ngspice::NgspiceTrace::new(cfg),
            }))
        })
    };

    let mut rt = build_browser(yaml).unwrap();
    let p_load = rt.port_id("power.load").unwrap();
    let p_rail = rt.port_id("power.rail").unwrap();
    let p_cur = rt.port_id("power.current").unwrap();
    assert!((rt.read(p_rail).unwrap() - 7.4).abs() < 1e-6);
    assert!((rt.read(p_cur).unwrap() - 0.074).abs() < 1e-6);

    rt.write(p_load, 20.0).unwrap();
    rt.advance_ns(500_000).unwrap();
    assert!((rt.read(p_cur).unwrap() - 0.37).abs() < 1e-6);

    let snap = rt.analog_trace_snapshot(0);
    let units: std::collections::BTreeMap<_, _> = snap
        .channels
        .iter()
        .map(|c| (c.name.as_str(), c.unit.as_str()))
        .collect();
    assert_eq!(units.get("plant.v_rail"), Some(&"V"));
    assert_eq!(units.get("plant.i_load"), Some(&"A"));

    // Negative controls through the browser Flex runtime:
    // 1. Unit mismatch on trace_amps port fails closed.
    let err = build_browser(&yaml.replace("unit: A", "unit: V"))
        .err()
        .expect("unit mismatch must fail")
        .to_string();
    assert!(err.contains("no implicit unit conversion"), "{err}");

    // 2. Missing input_sources mapping fails closed on browser Flex too.
    let no_input_sources = yaml.replace(
        "      input_sources:\n        r_load: { element: Rload1, scale: 1, offset: 0, default_value: 100 }\n",
        "",
    );
    let err = build_browser(&no_input_sources)
        .err()
        .expect("missing input_sources must fail")
        .to_string();
    assert!(
        err.contains("config.input_sources.r_load is required"),
        "{err}"
    );
}

#[test]
fn ngspice_scope_refuses_values_that_overflow_its_storage() {
    use labwired_core::cosim::{AnalogTraceRegistry, CosimSignals};
    let config = manifest(
        r#"
name: trace
chip: stm32f401
cosim_models:
  - id: plant
    adapter: ngspice
    model: rc.cir
    outputs: {v_out: board.analog.pa0_volts}
"#,
    );
    let registry = AnalogTraceRegistry::new();
    let mut trace = crate::ngspice::NgspiceTrace::new(&config.cosim_models[0]);
    trace.attach(&registry.handle(), "plant.");
    let mut outputs = CosimSignals::new();
    outputs.insert("v_out".into(), CosimSignalValue::F64(f64::MAX));
    assert!(trace.record(10, &outputs).is_err());
    assert!(registry.snapshot(0).samples.is_empty());
}

#[test]
fn ngspice_session_refuses_binary_runtime_snapshots() {
    use labwired_core::cosim::{CosimSession, CosimSignals, StaticCosimAdapter};
    let mut sim = build(PLAIN_SYSTEM);
    let config = manifest(
        r#"
name: snapshot
chip: stm32f401
cosim_models:
  - id: plant
    adapter: ngspice
    model: rc.cir
"#,
    );
    let bus = &sim.machine.as_ref().unwrap().bus;
    sim.cosim = CosimSession::new_with_factory(&config.cosim_models, bus, |_| {
        Ok(Box::new(StaticCosimAdapter::new(CosimSignals::new())))
    })
    .unwrap();
    assert!(sim.runtime_snapshot_refusal().unwrap().contains("ngspice"));
    sim.cosim = None;
    assert!(sim.runtime_snapshot_refusal().is_none());
}

#[test]
fn ngspice_failure_is_detected_before_esp32_aids_can_run() {
    use labwired_core::cosim::{CosimSession, CosimSignals, StaticCosimAdapter};
    let mut sim = build(PLAIN_SYSTEM);
    let config = manifest(
        r#"
name: failure
chip: stm32f401
cosim_models:
  - id: plant
    adapter: ngspice
    model: rc.cir
"#,
    );
    let bus = &sim.machine.as_ref().unwrap().bus;
    let mut session = CosimSession::new_with_factory(&config.cosim_models, bus, |_| {
        Ok(Box::new(StaticCosimAdapter::new(CosimSignals::new())))
    })
    .unwrap()
    .unwrap();
    session.latch_failure("solver failed".into());
    sim.cosim = Some(session);
    assert!(sim.ensure_cosim_healthy().is_err());
    sim.cosim = None;
    assert!(sim.ensure_cosim_healthy().is_ok());
}

#[test]
fn ui_controlled_resistance_updates_the_analog_trace() {
    let mut sim = build(
        r#"
name: wasm-controlled-resistor
chip: stm32f401
external_devices: []
cosim_models:
  - id: circuit
    adapter: analog
    step_ns: 100000
    inputs: { resistance: ui.resistor.ohms }
    config:
      netlist_text: |
        V1 in 0 dc 5
        Rfixed in out 1k
        Rvar out 0 1k
      probes: { voltage: "v(out)" }
      sources: { resistance: Rvar }
"#,
    );
    assert_eq!(
        sim.cosim.as_ref().unwrap().signals()["ui.resistor.ohms"],
        CosimSignalValue::F64(1000.0)
    );
    step_until(&mut sim, CYCLES_PER_MS, 20_000);
    let first = f64::from(sim.analog_trace_batch(0).samples.last().unwrap().values[0]);
    assert!((first - 2.5).abs() < 0.01, "{first}");
    sim.set_cosim_signal_number("ui.resistor.ohms", 9000.0)
        .expect("input is routed");
    step_until(&mut sim, CYCLES_PER_MS * 2, 20_000);
    let second = f64::from(sim.analog_trace_batch(0).samples.last().unwrap().values[0]);
    assert!((second - 4.5).abs() < 0.01, "{second}");
}

#[test]
fn ui_temperature_changes_a_beta_thermistor_trace() {
    let mut sim = build(
        r#"
name: wasm-beta-thermistor
chip: stm32f401
external_devices: []
cosim_models:
  - id: circuit
    adapter: analog
    step_ns: 100000
    inputs: { temperature: ui.sensor.temperature }
    config:
      netlist_text: |
        V1 in 0 dc 5
        Rfixed in out 10k
        Rntc out 0 10k
      probes: { voltage: "v(out)" }
      thermistors:
        temperature: { resistor: Rntc, r_ref_ohms: 10000, beta_kelvin: 3950, reference_c: 25, min_c: 0, max_c: 85 }
"#,
    );
    assert_eq!(
        sim.cosim.as_ref().unwrap().signals()["ui.sensor.temperature"],
        CosimSignalValue::F64(25.0)
    );
    step_until(&mut sim, CYCLES_PER_MS, 20_000);
    let first = f64::from(sim.analog_trace_batch(0).samples.last().unwrap().values[0]);
    assert!((first - 2.5).abs() < 0.01, "{first}");
    sim.set_cosim_signal_number("ui.sensor.temperature", 85.0)
        .expect("input is routed");
    step_until(&mut sim, CYCLES_PER_MS * 2, 20_000);
    let second = f64::from(sim.analog_trace_batch(0).samples.last().unwrap().values[0]);
    let resistance = 10_000.0 * (3950.0_f64 * (1.0 / 358.15 - 1.0 / 298.15)).exp();
    assert!(
        (second - 5.0 * resistance / (10_000.0 + resistance)).abs() < 0.01,
        "{second}"
    );
}

/// The browser Flex constructor builds its models through the same factory as
/// `WasmSimulator`: without a callback an `adapter: ngspice` model is refused
/// with the same message (no native solver host is started), and a model of
/// another adapter is built and primed as before (negative control).
#[test]
fn browser_flex_builds_ngspice_through_the_shared_factory() {
    const NGSPICE: &str = r#"
schema_version: 1
name: flex-ngspice-callback
ports:
  - { name: enable, signal: fw.enable, access: write, kind: bool, initial: 0 }
  - { name: volts, signal: plant.volts, access: read, kind: number, unit: V }
cosim_models:
  - id: plant
    adapter: ngspice
    model: rc.cir
    step_ns: 100000
    inputs: { supply: fw.enable }
    outputs: { v_out: plant.volts }
    config:
      input_sources: { supply: { element: Vsup, scale: 3.3, offset: 0 } }
      output_nodes: { v_out: { node: out, scale: 1, offset: 0 } }
"#;
    let error = crate::flex::WasmFlexRuntime::build_for_test(NGSPICE)
        .err()
        .expect("no callback: refused");
    assert!(
        error
            .to_string()
            .contains("plant needs an ngspice callback"),
        "{error}"
    );
    const BEHAVIOR: &str = r#"
schema_version: 1
name: flex-behavior
ports:
  - { name: command, signal: command, access: write, kind: bool, initial: 1 }
  - { name: echo, signal: echo, access: read, kind: bool }
cosim_models:
  - id: echo
    adapter: behavior
    step_ns: 1000
    inputs: { enable: command }
    outputs: { echo: echo }
    config:
      behavior:
        primitive: gpio_device
        outputs: [echo]
        pin_defaults: { echo: false }
        rules:
          - on: { input: enable }
            do: [{ pin: echo, level: 'input(enable)' }]
"#;
    crate::flex::WasmFlexRuntime::build_for_test(BEHAVIOR).expect("behavior builds");
}

/// Classic ESP32 uses a programmatic bus. Its browser constructor must still
/// retain the resolved descriptor's electrical levels before binding an analog
/// voltage to GPIO18 (the MOSFET motor driver's gate feedback path).
#[test]
fn esp32_browser_analog_gpio_uses_descriptor_levels() {
    use labwired_core::bus::Bus;
    let chip: ChipDescriptor =
        serde_yaml::from_str(include_str!("../../../configs/chips/esp32.yaml")).unwrap();
    let cfg = manifest(
        r#"
name: esp32-analog-gpio
chip: esp32
external_devices: []
cosim_models:
  - id: gate
    adapter: analog
    step_ns: 1000
    inputs: { drive: ui.pad_voltage }
    outputs: { pad: board.gpio_in.gpio18 }
    config:
      netlist_text: |
        Vdrive pad 0 dc 0
        Rload pad 0 10k
      probes: { pad: "v(pad)" }
      sources: { drive: Vdrive }
"#,
    );
    let fw = include_bytes!("../../../tests/fixtures/tier1/esp32.elf");
    let mut sim = WasmSimulator::new_from_config_xtensa_esp32(&chip, &cfg, fw)
        .unwrap_or_else(|_| panic!("classic ESP32 browser constructor"));
    sim.attach_cosim(&cfg)
        .expect("voltage-to-GPIO route binds using chip thresholds");
    for (volts, high) in [(3.0, true), (0.5, false)] {
        sim.set_cosim_signal_number("ui.pad_voltage", volts)
            .unwrap();
        sim.advance_machine(AdvanceRequest::run(Some(2400)))
            .unwrap_or_else(|error| match error {
                crate::cosim::AdvanceFailure::Machine(error) => panic!("machine: {error}"),
                crate::cosim::AdvanceFailure::Cosim(error) => panic!("cosim: {error}"),
            });
        let pad = sim
            .machine
            .as_ref()
            .unwrap()
            .bus
            .read_u32(0x3ff4_403c)
            .unwrap();
        assert_eq!(pad & (1 << 18) != 0, high, "GPIO18 at {volts} V");
    }
    assert_eq!(
        sim.cosim.as_ref().unwrap().cpu_hz(),
        chip.cpu_hz,
        "analog time must use the descriptor's ESP32 clock"
    );

    // The co-simulation timeline honors the manifest clock override,
    // matching the descriptor-built bus's precedence.
    let mut cfg = cfg;
    cfg.cpu_hz = Some(chip.cpu_hz / 2);
    let mut sim = WasmSimulator::new_from_config_xtensa_esp32(&chip, &cfg, fw)
        .unwrap_or_else(|_| panic!("classic ESP32 browser constructor"));
    sim.attach_cosim(&cfg)
        .expect("analog routes bind with a manifest clock");
    assert_eq!(sim.cosim.as_ref().unwrap().cpu_hz(), chip.cpu_hz / 2);
}

#[test]
fn browser_analog_adapter_reports_unsupported_model_parameters() {
    let error = attach_error(
        r#"
name: wasm-analog-model-coverage
chip: stm32f401
cosim_models:
  - id: vendor_circuit
    adapter: analog
    step_ns: 100000
    config:
      netlist_text: |
        V1 in 0 dc 1
        R1 in out 1k
        D1 out 0 vendor
        .model vendor D(IS=2n XTI=3)
      probes: { out: "v(out)" }
"#,
    );
    assert!(
        error.contains("vendor_circuit") && error.contains("XTI") && error.contains("ngspice"),
        "{error}"
    );
}
