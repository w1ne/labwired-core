//! ESP32 TWAI controllers on a world's timed `can_bus` next to an STM32H563
//! FDCAN: an ESP32-C3 (`twai0`, the S3/C3 TWAI) and a classic ESP32
//! (`twai`) exchange frames with the H563 `fdcan1` in both directions, and a
//! TWAI on the wrong bit rate delivers nothing.
//!
//! Each node runs an idle loop that never touches CAN; every controller
//! register access below goes through World -> MachineTrait -> SystemBus, as
//! firmware's would. The TWAI is set up the way ESP-IDF v4.4 `twai_driver_
//! install` + `twai_start` do it: reset mode, bus timing, accept-all filter,
//! interrupt enables, operating mode.

use labwired_config::{EnvironmentManifest, InterconnectConfig, NodeConfig};
use labwired_core::bus::bus_trace::{BusDir, BusPayload};
use labwired_core::network::timed_can::CanTxOutcome;
use labwired_core::system::node::NodeFirmware;
use labwired_core::world::{MachineTrait, ResolvedWorldNode, World};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

const RCC_APB1HENR: u64 = 0x4402_0C00 + 0x0A0;
const FDCAN: u64 = 0x4000_A400;
const FDCAN_CCCR: u64 = FDCAN + 0x018;
const FDCAN_TXBAR: u64 = FDCAN + 0x0CC;
const FDCAN_TX_BUF0: u64 = FDCAN + 0x800 + 0x278;

const C3_TWAI: u64 = 0x6002_B000;
const ESP32_TWAI: u64 = 0x3FF6_B000;
const MODE: u64 = 0x00;
const CMD: u64 = 0x04;
const STATUS: u64 = 0x08;
const INTERRUPT: u64 = 0x0C;
const INT_ENA: u64 = 0x10;
const BUS_TIMING_0: u64 = 0x18;
const BUS_TIMING_1: u64 = 0x1C;
const TX_ERR_CNT: u64 = 0x3C;
const FRAME: u64 = 0x40;
const RX_MSG_CNT: u64 = 0x74;

const MODE_RESET: u8 = 1;
const MODE_SINGLE_FILTER: u8 = 1 << 3;
const CMD_TX_REQ: u8 = 1;
const CMD_RELEASE_RX_BUF: u8 = 1 << 2;
const STATUS_RX_BUF: u8 = 1;
const STATUS_TX_COMPLETE: u8 = 1 << 3;
const STATUS_TX_DONE: u8 = (1 << 2) | STATUS_TX_COMPLETE;
const INT_RX: u8 = 1;
const INT_TX: u8 = 1 << 1;
const INT_BUS_ERR: u8 = 1 << 7;
/// TWAI_TIMING_CONFIG_500KBITS(): brp 8 (field 3), tseg1 15, tseg2 4.
const BT0_500K: u8 = 3;
const BT1_500K: u8 = (3 << 4) | 14;
/// The field bug: brp 16 gives 250 kbit/s.
const BT0_250K: u8 = 7;

const US: u64 = 1_000_000;
const MS: u64 = 1_000_000_000;

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// An ELF32 with one executable PT_LOAD of `code` at `base`, entered at
/// `entry`.
fn elf(machine: u16, base: u32, entry: u32, code: &[u8]) -> Vec<u8> {
    let mut e = vec![0u8; 0x100];
    e[..16].copy_from_slice(&[0x7F, b'E', b'L', b'F', 1, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    let put16 =
        |e: &mut Vec<u8>, at: usize, v: u16| e[at..at + 2].copy_from_slice(&v.to_le_bytes());
    let put32 =
        |e: &mut Vec<u8>, at: usize, v: u32| e[at..at + 4].copy_from_slice(&v.to_le_bytes());
    put16(&mut e, 16, 2); // ET_EXEC
    put16(&mut e, 18, machine);
    put32(&mut e, 20, 1);
    put32(&mut e, 24, entry);
    put32(&mut e, 28, 52); // phoff
    put16(&mut e, 40, 52);
    put16(&mut e, 42, 32);
    put16(&mut e, 44, 1);
    put16(&mut e, 46, 40);
    put32(&mut e, 52, 1); // PT_LOAD
    put32(&mut e, 56, 0x100);
    put32(&mut e, 60, base);
    put32(&mut e, 64, base);
    put32(&mut e, 68, code.len() as u32);
    put32(&mut e, 72, code.len() as u32);
    put32(&mut e, 76, 5); // R+X
    put32(&mut e, 80, 4);
    e.extend_from_slice(code);
    e
}

/// Cortex-M: vector table (SP, reset), then `b .`.
fn h563_idle() -> Vec<u8> {
    let mut code = Vec::new();
    code.extend_from_slice(&0x2000_2000u32.to_le_bytes());
    code.extend_from_slice(&0x0800_0009u32.to_le_bytes());
    code.extend_from_slice(&[0xFE, 0xE7, 0x00, 0xBF]);
    elf(40, 0x0800_0000, 0x0800_0009, &code)
}

/// RISC-V `j .` at the C3 flash base.
fn c3_idle() -> Vec<u8> {
    elf(243, 0x4200_0000, 0x4200_0000, &0x0000_006Fu32.to_le_bytes())
}

/// Xtensa `j .` at the classic ESP32 flash base.
fn esp32_idle() -> Vec<u8> {
    elf(94, 0x400D_0000, 0x400D_0000, &[0x06, 0xFF, 0xFF, 0x00])
}

fn resolved(id: &str, system: &str, firmware: Vec<u8>) -> ResolvedWorldNode {
    let path = repo_root().join("crates/core/tests/fixtures").join(system);
    let system = labwired_config::SystemManifest::from_file(&path).unwrap();
    let chip =
        labwired_config::ChipDescriptor::from_file(path.parent().unwrap().join(&system.chip))
            .unwrap();
    ResolvedWorldNode {
        id: id.to_string(),
        system,
        chip,
        firmware: NodeFirmware::Elf(firmware),
        blobs: Default::default(),
    }
}

/// `ecu` (H563 `fdcan1`) and `esp` (`esp_kind` = "c3" or "esp32") on one
/// timed bus.
fn world(esp_kind: &str, bitrate: Option<u64>) -> World {
    let (esp, endpoint) = match esp_kind {
        "c3" => (
            resolved("esp", "esp32c3-can-world-system.yaml", c3_idle()),
            "twai0",
        ),
        _ => (
            resolved("esp", "esp32-can-world-system.yaml", esp32_idle()),
            "twai",
        ),
    };
    let nodes = vec![
        resolved("ecu", "h563-can-world-system.yaml", h563_idle()),
        esp,
    ];
    let endpoints = [("ecu", "fdcan1"), ("esp", endpoint)]
        .iter()
        .map(|(n, e)| {
            (
                serde_yaml::Value::String(n.to_string()),
                serde_yaml::Value::String(e.to_string()),
            )
        })
        .collect();
    let mut config = HashMap::from([(
        "endpoints".to_string(),
        serde_yaml::Value::Mapping(endpoints),
    )]);
    if let Some(b) = bitrate {
        config.insert("bitrate".to_string(), serde_yaml::Value::Number(b.into()));
    }
    let manifest = EnvironmentManifest {
        schema_version: "1.0".to_string(),
        name: "h563-and-esp-on-can".to_string(),
        nodes: ["ecu", "esp"]
            .iter()
            .map(|id| NodeConfig {
                id: id.to_string(),
                system: "unused.yaml".to_string(),
                firmware: "unused.elf".to_string(),
                config_overrides: HashMap::new(),
                profile: None,
            })
            .collect(),
        interconnects: vec![InterconnectConfig {
            r#type: "can_bus".to_string(),
            nodes: vec!["ecu".to_string(), "esp".to_string()],
            config,
        }],
        cosim_models: Vec::new(),
        rf: None,
    };
    World::from_resolved(manifest, nodes).expect("H563 + ESP32 TWAI on one timed bus")
}

fn machine<'a>(world: &'a mut World, id: &str) -> &'a mut dyn MachineTrait {
    world.machines.get_mut(id).unwrap().as_mut()
}

fn wr32(m: &mut dyn MachineTrait, addr: u64, value: u32) {
    for (i, b) in value.to_le_bytes().into_iter().enumerate() {
        m.write_u8(addr + i as u64, b).unwrap();
    }
}

/// The H563 `fdcan1` at its reset bit timing (500 kbit/s from the 8 MHz
/// kernel clock): bus clock on, leave INIT.
fn start_fdcan(m: &mut dyn MachineTrait) {
    wr32(m, RCC_APB1HENR, 1 << 9);
    wr32(m, FDCAN_CCCR, 0);
}

fn fdcan_send(m: &mut dyn MachineTrait, id: u32, payload: u8) {
    wr32(m, FDCAN_TX_BUF0, id << 18);
    wr32(m, FDCAN_TX_BUF0 + 4, 1 << 16);
    wr32(m, FDCAN_TX_BUF0 + 8, u32::from(payload));
    wr32(m, FDCAN_TXBAR, 1);
}

/// Frames the H563 took into its RX FIFO, `(id, first data byte)`.
fn fdcan_received(world: &World) -> Vec<(u32, u8)> {
    world.machines["ecu"]
        .bus_trace_snapshot()
        .into_iter()
        .filter_map(|e| match e.payload {
            BusPayload::Can {
                direction: BusDir::Rx,
                id,
                data,
                ..
            } => Some((id, data.first().copied().unwrap_or(0))),
            _ => None,
        })
        .collect()
}

/// ESP-IDF `twai_driver_install` + `twai_start`.
fn start_twai(m: &mut dyn MachineTrait, base: u64, bt0: u8) {
    m.write_u8(base + MODE, MODE_RESET | MODE_SINGLE_FILTER)
        .unwrap();
    m.write_u8(base + BUS_TIMING_0, bt0).unwrap();
    m.write_u8(base + BUS_TIMING_1, BT1_500K).unwrap();
    // TWAI_FILTER_CONFIG_ACCEPT_ALL(): ACR 0, AMR 0xFF.
    for i in 0..4 {
        m.write_u8(base + FRAME + i * 4, 0).unwrap();
        m.write_u8(base + FRAME + 0x10 + i * 4, 0xFF).unwrap();
    }
    m.write_u8(base + INT_ENA, INT_RX | INT_TX | INT_BUS_ERR)
        .unwrap();
    m.write_u8(base + MODE, MODE_SINGLE_FILTER).unwrap();
}

/// Load the PeliCAN TX buffer and request a transmission.
fn twai_send(m: &mut dyn MachineTrait, base: u64, id: u32, extended: bool, data: &[u8]) {
    let mut b = vec![(u8::from(extended) << 7) | data.len() as u8];
    if extended {
        b.extend_from_slice(&[
            (id >> 21) as u8,
            (id >> 13) as u8,
            (id >> 5) as u8,
            ((id & 0x1F) << 3) as u8,
        ]);
    } else {
        b.extend_from_slice(&[(id >> 3) as u8, ((id & 7) << 5) as u8]);
    }
    b.extend_from_slice(data);
    for (i, v) in b.iter().enumerate() {
        m.write_u8(base + FRAME + i as u64 * 4, *v).unwrap();
    }
    m.write_u8(base + CMD, CMD_TX_REQ).unwrap();
}

/// Read the RX FIFO head as `(id, extended, data)` and release it.
fn twai_take(m: &mut dyn MachineTrait, base: u64) -> (u32, bool, Vec<u8>) {
    let b: Vec<u8> = (0..13)
        .map(|i| m.read_u8(base + FRAME + i * 4).unwrap())
        .collect();
    let extended = b[0] & 0x80 != 0;
    let dlc = usize::from(b[0] & 0x0F);
    let (id, at) = if extended {
        (
            (u32::from(b[1]) << 21)
                | (u32::from(b[2]) << 13)
                | (u32::from(b[3]) << 5)
                | (u32::from(b[4]) >> 3),
            5,
        )
    } else {
        ((u32::from(b[1]) << 3) | (u32::from(b[2]) >> 5), 3)
    };
    m.write_u8(base + CMD, CMD_RELEASE_RX_BUF).unwrap();
    (id, extended, b[at..at + dlc].to_vec())
}

fn rd(m: &dyn MachineTrait, addr: u64) -> u8 {
    m.read_u8(addr).unwrap()
}

fn run(world: &mut World, until_ps: u64) {
    let results = world
        .run_until_ps(until_ps)
        .expect("a CAN world has a round clock");
    assert!(results.values().all(Result::is_ok), "{results:?}");
}

/// Boot two different Arduino sketches, then drive their TWAI registers
/// through the same World interface as the idle-firmware tests below.
#[test]
fn two_arduino_esp32_nodes_run_their_own_sketches_and_exchange_can() {
    use std::sync::{Arc, Mutex};

    let manifest = serde_yaml::from_str(
        r#"
schema_version: "1.0"
name: two-arduino
nodes:
  - id: counter
    system: configs/systems/esp32-wroom-32.yaml
    firmware: tests/fixtures/source-debug/esp32-arduino.elf
    profile: arduino-esp32
  - id: serial
    system: configs/systems/esp32-wroom-32.yaml
    firmware: crates/cli/tests/fixtures/esp32_arduino_idf5_serial/firmware.elf
    profile: arduino-esp32
interconnects:
  - type: can_bus
    nodes: [counter, serial]
    config:
      endpoints: { counter: twai, serial: twai }
      bitrate: 500000
"#,
    )
    .unwrap();
    let mut world = World::from_manifest(manifest, &repo_root()).unwrap();
    let [counter, serial] = ["counter", "serial"].map(|id| {
        let sink = Arc::new(Mutex::new(Vec::new()));
        world.attach_node_console(id, sink.clone(), false).unwrap();
        sink
    });
    for ms in 1..=100 {
        run(&mut world, ms * MS);
        if counter.lock().unwrap().ends_with(b"1\r\n")
            && serial.lock().unwrap().ends_with(b"tick\r\n")
        {
            break;
        }
    }
    let counter = String::from_utf8_lossy(&counter.lock().unwrap()).into_owned();
    let serial = String::from_utf8_lossy(&serial.lock().unwrap()).into_owned();
    assert!(
        counter.lines().any(|l| l == "1") && !counter.contains("idf5-boot"),
        "{counter:?}"
    );
    assert!(
        serial.contains("idf5-boot") && serial.lines().any(|l| l == "tick"),
        "{serial:?}"
    );

    for id in ["counter", "serial"] {
        start_twai(machine(&mut world, id), ESP32_TWAI, BT0_500K);
    }
    let now = world.round_now_ps().unwrap();
    run(&mut world, now + 100 * US);
    twai_send(
        machine(&mut world, "counter"),
        ESP32_TWAI,
        0x123,
        false,
        &[0xA5, 0x5A],
    );
    run(&mut world, now + 400 * US);
    let receiver = machine(&mut world, "serial");
    assert_eq!(rd(receiver, ESP32_TWAI + RX_MSG_CNT), 1);
    assert_eq!(
        twai_take(receiver, ESP32_TWAI),
        (0x123, false, vec![0xA5, 0x5A])
    );
}

/// Both directions between the H563 FDCAN and an ESP TWAI at 500 kbit/s.
fn exchange(esp_kind: &str, base: u64) {
    let mut world = world(esp_kind, None);
    start_fdcan(machine(&mut world, "ecu"));
    start_twai(machine(&mut world, "esp"), base, BT0_500K);
    run(&mut world, 100 * US);

    // ESP -> H563: a standard and an extended frame.
    twai_send(
        machine(&mut world, "esp"),
        base,
        0x123,
        false,
        &[0xA5, 0x5A],
    );
    assert_eq!(
        rd(machine(&mut world, "esp"), base + STATUS) & STATUS_TX_DONE,
        0,
        "TX buffer locked while the frame is on the wire"
    );
    run(&mut world, 400 * US);
    let esp = machine(&mut world, "esp");
    assert_eq!(rd(esp, base + STATUS) & STATUS_TX_DONE, STATUS_TX_DONE);
    assert_eq!(rd(esp, base + INTERRUPT) & INT_TX, INT_TX);
    twai_send(esp, base, 0x1234_5678, true, &[0x42]);
    run(&mut world, 700 * US);
    assert_eq!(
        fdcan_received(&world),
        vec![(0x123, 0xA5), (0x1234_5678, 0x42)]
    );

    // H563 -> ESP.
    fdcan_send(machine(&mut world, "ecu"), 0x321, 0x77);
    run(&mut world, MS);
    let esp = machine(&mut world, "esp");
    assert_eq!(rd(esp, base + RX_MSG_CNT), 1);
    assert_ne!(rd(esp, base + STATUS) & STATUS_RX_BUF, 0);
    assert_eq!(rd(esp, base + INTERRUPT) & INT_RX, INT_RX);
    assert_eq!(twai_take(esp, base), (0x321, false, vec![0x77]));
    assert_eq!(rd(esp, base + RX_MSG_CNT), 0);
    assert_eq!(rd(esp, base + STATUS) & STATUS_RX_BUF, 0);

    let bus = &world.can_bus_reports()[0];
    assert!(bus.timed);
    assert_eq!(bus.bitrate, 500_000);
    assert!(bus
        .nodes
        .iter()
        .all(|n| n.bitrate == Some(500_000) && n.on_bus));
    let esp_node = bus.nodes.iter().find(|n| n.node == "esp").unwrap();
    assert_eq!(esp_node.clock_hz, 80_000_000);
    let rows: Vec<_> = bus
        .frames
        .iter()
        .map(|f| (f.from.as_str(), f.id, f.result))
        .collect();
    assert_eq!(
        rows,
        vec![
            ("esp", 0x123, CanTxOutcome::Ok),
            ("esp", 0x1234_5678, CanTxOutcome::Ok),
            ("ecu", 0x321, CanTxOutcome::Ok),
        ]
    );
}

#[test]
fn esp32c3_twai_and_h563_fdcan_exchange_frames_on_a_timed_bus() {
    exchange("c3", C3_TWAI);
}

#[test]
fn classic_esp32_twai_and_h563_fdcan_exchange_frames_on_a_timed_bus() {
    exchange("esp32", ESP32_TWAI);
}

/// Negative control: the C3 programmed for 250 kbit/s on a 500 kbit/s bus.
/// Its frame ends in error frames, and the H563's frame is destroyed by its
/// error flags: nothing is delivered either way.
#[test]
fn esp32c3_twai_on_the_wrong_bitrate_delivers_nothing() {
    let mut world = world("c3", Some(500_000));
    start_fdcan(machine(&mut world, "ecu"));
    start_twai(machine(&mut world, "esp"), C3_TWAI, BT0_250K);
    run(&mut world, 100 * US);
    twai_send(machine(&mut world, "esp"), C3_TWAI, 0x123, false, &[0xA5]);
    fdcan_send(machine(&mut world, "ecu"), 0x321, 0x77);
    run(&mut world, 2 * MS);

    assert!(fdcan_received(&world).is_empty());
    let esp = machine(&mut world, "esp");
    assert_eq!(rd(esp, C3_TWAI + RX_MSG_CNT), 0);
    assert_eq!(
        rd(esp, C3_TWAI + STATUS) & STATUS_TX_COMPLETE,
        0,
        "the frame never completed"
    );
    assert_ne!(rd(esp, C3_TWAI + TX_ERR_CNT), 0);
    assert_ne!(rd(esp, C3_TWAI + INTERRUPT) & INT_BUS_ERR, 0);

    let bus = &world.can_bus_reports()[0];
    let esp_node = bus.nodes.iter().find(|n| n.node == "esp").unwrap();
    assert_eq!(esp_node.bitrate, Some(250_000));
    assert!(bus.totals.error > 0, "{:?}", bus.totals);
    assert_eq!(bus.totals.ok, 0, "{:?}", bus.totals);
}

/// A classic-ESP32 node's GPIO driven with volts by a world circuit (an LED
/// net the firmware may also drive). The node bank is programmatic, so the
/// chip's `io_voltage_v` / `gpio_input_thresholds` must still reach the bus;
/// without them the world refused to build. Negative control: the same world
/// on a descriptor with no thresholds fails naming the missing key.
#[test]
fn classic_esp32_node_accepts_a_volts_driven_pin() {
    let model = r#"
name: esp32-led-net
nodes:
  - {id: esp, system: unused.yaml, firmware: unused.elf}
cosim_models:
  - id: circuit
    adapter: analog
    step_ns: 1000
    inputs:
      drive: node.esp.board.gpio_pad.gpio25
    outputs:
      pin: node.esp.board.gpio_in.gpio25
    config:
      substeps: 1
      netlist_text: |
        Vrail rail 0 dc 3.3
        S1 rail led drive ron=1 roff=1e12
        R1 led 0 330
        .end
      probes:
        pin: v(led)
"#;
    let build = |thresholds: bool| {
        let manifest: EnvironmentManifest = serde_yaml::from_str(model).unwrap();
        let mut node = resolved("esp", "esp32-can-world-system.yaml", esp32_idle());
        assert!(node.chip.gpio_input_thresholds.is_some(), "esp32.yaml");
        if !thresholds {
            node.chip.gpio_input_thresholds = None;
        }
        World::from_resolved(manifest, vec![node]).map(|_| ())
    };
    build(true).expect("classic ESP32 node must bind a volts-driven pin");
    let error = format!("{:#}", build(false).expect_err("no thresholds must refuse"));
    assert!(error.contains("gpio_input_thresholds"), "{error}");
}
