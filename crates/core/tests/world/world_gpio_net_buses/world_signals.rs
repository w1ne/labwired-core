// SPDX-License-Identifier: MIT
use super::*;
use labwired_config::{ChipDescriptor, NodeConfig, SystemManifest};
use labwired_core::system::node::{build_node, NodeFirmware};
use labwired_core::world::{MachineTrait, ResolvedWorldNode, WorldSignalReport};
use std::path::Path;

fn resolve(root: &Path, node: &NodeConfig) -> ResolvedWorldNode {
    let path = root.join(&node.system);
    let system = SystemManifest::from_file(&path).unwrap();
    let chip = ChipDescriptor::from_file(path.parent().unwrap().join(&system.chip)).unwrap();
    ResolvedWorldNode {
        id: node.id.clone(),
        system,
        chip,
        firmware: NodeFirmware::from_file(&root.join(&node.firmware)).unwrap(),
        blobs: Default::default(),
    }
}

fn prebuild(node: ResolvedWorldNode) -> (String, u64, Box<dyn MachineTrait>) {
    let hz = node.system.cpu_hz.unwrap_or(node.chip.cpu_hz);
    let machine = build_node(&node.id, &node.chip, &node.system, node.firmware).unwrap();
    (node.id, hz, machine)
}

fn mixed_world(env: EnvironmentManifest, root: &Path, prebuilt: &[&str]) -> World {
    let (machines, nodes): (Vec<_>, _) = env
        .nodes
        .iter()
        .map(|n| resolve(root, n))
        .partition(|n| prebuilt.contains(&n.id.as_str()));
    assert_eq!(machines.len(), prebuilt.len());
    World::from_resolved_with_machines(env, nodes, machines.into_iter().map(prebuild).collect())
        .unwrap()
}

fn run_until(world: &mut World, ps: u64) {
    for (id, r) in world.run_until_ps(ps).unwrap() {
        r.unwrap_or_else(|e| panic!("node {id}: {e:?}"));
    }
}

#[test]
fn gpio_reports_distinguish_drivers_from_receivers_and_survive_rearming() {
    use labwired_core::machine::world_hooks::ObserverRef;

    let root = example().join("../gpio-net-two-boards");
    let env = EnvironmentManifest::from_file(root.join("env.yaml")).unwrap();
    let mut world = mixed_world(env, &root, &["avr"]);
    let watch = [ObserverRef {
        kind: "gpio".into(),
        peripheral: "gpiob".into(),
        pin: 0,
        line: None,
    }];
    world
        .machines
        .get_mut("stm")
        .unwrap()
        .observer_watch(&watch);
    run_until(&mut world, 1_200_000_000);
    let before = world.node_report("avr").unwrap();
    // Changing the analyzer during the ten pulses must preserve both the
    // world's output history and the net's scheduled deliveries.
    world.machines.get_mut("avr").unwrap().observer_watch(&[]);
    run_until(&mut world, 4_000_000_000);
    let measured = world.machines.get_mut("stm").unwrap().observer_edges(0);
    assert_eq!(measured.edges.len(), 20);
    let report = world.world_signal_report();
    let source = &report.nodes["avr"];
    let receiver = &report.nodes["stm"];
    assert!(!source.gpio_truncated && !receiver.gpio_truncated);
    assert!(receiver.motors.is_empty());
    let edges = &source.gpio_transitions;
    let prefix = &before.gpio_transitions;
    assert!(!prefix.is_empty() && prefix.len() < 20);
    assert!(edges.starts_with(prefix));
    let irq: Vec<_> = edges
        .iter()
        .filter(|e| e.port == "portd" && e.pin == 2)
        .collect();
    assert_eq!(irq.len(), 20);
    for (i, edge) in irq.iter().enumerate() {
        assert_eq!(edge.high, i % 2 == 0);
        let t = edge.time_ns;
        let delivered = measured.edges[i].cycle * 1_000_000_000 / world.node_hz("stm").unwrap();
        assert!(t < delivered && delivered - t < 1000, "{t} -> {delivered}");
    }
    let stm = &receiver.gpio_transitions;
    assert!(!stm.iter().any(|e| e.port == "gpiob" && e.pin == 0));
    assert_eq!(
        stm.iter()
            .filter(|e| e.port == "gpiob" && e.pin == 1)
            .count(),
        14
    );
    assert_eq!(report, world.world_signal_report());
    assert!(world.node_report("absent").is_none());
}

#[test]
fn prebuilt_controller_drives_a_local_stepper_alongside_world_spi() {
    let root = example();
    let mut env = EnvironmentManifest::from_file(root.join("env-signals.yaml")).unwrap();
    // Keep only the SPI link, leaving the controller's PA0 off all world nets.
    env.nodes
        .retain(|n| matches!(n.id.as_str(), "ctl" | "esp_spi"));
    env.interconnects
        .retain(|ic| ic.nodes.iter().any(|id| id == "esp_spi"));
    let mut controller = resolve(&root, &env.nodes[0]);
    controller.system.external_devices = serde_yaml::from_str(
        r#"
- id: shaft
  type: stepper
  connection: gpio
  config: {step_pin: PA0, dir_pin: PA1}
"#,
    )
    .unwrap();
    let peer = resolve(&root, &env.nodes[1]);
    let mut world =
        World::from_resolved_with_machines(env, vec![peer], vec![prebuild(controller)]).unwrap();
    run_until(&mut world, 1_000_000_000);
    let report = world.world_signal_report();
    assert_eq!(report.spi.len(), 4);
    assert!(report.nodes["esp_spi"].motors.is_empty());
    let ctl = &report.nodes["ctl"];
    assert!(!ctl.gpio_truncated);
    let steps = ctl
        .gpio_transitions
        .iter()
        .filter(|e| e.port == "gpioa" && e.pin == 0);
    assert_eq!(steps.count(), 20);
    assert_eq!(ctl.motors, world.machines["ctl"].motor_snapshots());
    assert_eq!(ctl.motors[0].id, "shaft");
    assert!((ctl.motors[0].position_rad.abs() - std::f64::consts::PI / 10.0).abs() < 1e-8);
}

#[test]
fn unclocked_outputs_cannot_claim_a_complete_trace() {
    let mut env = EnvironmentManifest::from_file(example().join("env-signals.yaml")).unwrap();
    env.nodes.truncate(1);
    env.interconnects.clear();
    let mut node = resolve(&example(), &env.nodes[0]);
    node.system.cpu_hz = Some(0);
    let mut world = World::from_resolved(env, vec![node]).unwrap();
    assert_eq!(world.node_hz("ctl"), None);
    assert!(world.step_rounds(30_000).values().all(Result::is_ok));
    let report = world.node_report("ctl").unwrap();
    assert!(report.gpio_truncated);
    assert!(report.gpio_transitions.is_empty());
}

#[test]
fn continuously_toggling_firmware_overflows_only_its_own_trace() {
    let root = example().join("../..");
    let env: EnvironmentManifest = serde_yaml::from_str(
        r#"
name: overflow
nodes:
  - id: fast
    system: examples/dspic33fj32mc204/system.yaml
    firmware: examples/dspic33fj32mc204/firmware/dspic33fj32mc204-xc16-uart-smoke.elf
  - id: quiet
    system: examples/gpio-net-buses/system.yaml
    firmware: examples/gpio-net-buses/firmware/signals.elf
"#,
    )
    .unwrap();
    let mut world = World::from_manifest(env, &root).unwrap();
    assert!(world.step_rounds(1000).values().all(Result::is_ok));
    let early = world.node_report("fast").unwrap();
    assert!(!early.gpio_truncated && !early.gpio_transitions.is_empty());
    assert!(world.step_rounds(300_000).values().all(Result::is_ok));
    let report = world.world_signal_report();
    let fast = &report.nodes["fast"];
    assert!(fast.gpio_truncated);
    assert!(!report.nodes["quiet"].gpio_truncated);
    let edges = &fast.gpio_transitions;
    assert!(edges.starts_with(&early.gpio_transitions));
    assert_eq!(
        edges.len(),
        labwired_core::logic_capture::LOGIC_RING_CAPACITY
    );
    assert!(edges.iter().all(|e| e.port == "gpiob" && e.pin == 0));
    // The XC16 LATB toggle loop takes four cycles at 40 MHz.
    assert!(edges
        .windows(2)
        .all(|p| p[0].high != p[1].high && p[1].time_ns == p[0].time_ns + 100));
}

fn signals(edit: impl FnOnce(&mut EnvironmentManifest)) -> World {
    let mut env = EnvironmentManifest::from_file(example().join("env-signals.yaml")).unwrap();
    edit(&mut env);
    let mut world = World::from_manifest(env, &example()).unwrap();
    run_until(&mut world, 3_000_000_000);
    world
}

#[test]
fn mixed_arch_bitbang_shared_buses_capture_and_adc() {
    let world = signals(|_| {});
    let ctl = result(&world, "ctl", 13);
    let reports = world.gpio_net_reports();
    let signals = world.world_signal_report();
    assert_eq!(ctl[12], 1, "{ctl:x?} {reports:?}");
    no_contention(&reports);
    assert_eq!(&ctl[..5], &[0x81, 0x82, 0x83, 0x84, 0]);
    assert_eq!(&result(&world, "esp_spi", 5), &[0xa5, 0x3c, 0x5a, 0xc3, 32]);
    assert_eq!(net(&reports, "clock").edges, 80); // includes deselected clocks
    assert_eq!(net(&reports, "select").protocol, Some("world_spi"));
    assert!(!signals.truncated);
    assert_eq!(signals.spi.len(), 4);
    for (i, b) in signals.spi.iter().enumerate() {
        assert_eq!(b.cs, "select");
        assert_eq!(b.miso, Some(0x81 + i as u8));
        assert_eq!(b.mosi, Some([0xa5, 0x3c, 0x5a, 0xc3][i]));
    }
    assert!(signals.spi.windows(2).all(|p| p[0].t_ps < p[1].t_ps));
    check_i2c_capture_and_adc(&world, &ctl, &signals);
}

fn check_i2c_capture_and_adc(world: &World, ctl: &[u32], signals: &WorldSignalReport) {
    assert_eq!(&ctl[5..12], &[0, 0, 1, 0xde, 0xad, 0xdf, 0xac]);
    assert_eq!(&result(world, "esp_i2c", 5), &[2, 0xde, 0xad, 4, 2]);
    // TXIS preloads one more byte when byte two enters the shift register.
    // The final NACK leaves that third byte queued, never on the wire.
    assert_eq!(&result(world, "other", 5), &[2, 0xdf, 0xac, 4, 3]);
    assert_eq!(signals.i2c.len(), 19);
    for i in 0..2 {
        let frames = &signals.i2c[9 * i..9 * i + 9];
        let addr = 0x42 + i as u8;
        let d = 0xde + i as u8;
        let e = 0xad - i as u8;
        let want = [addr * 2, 0x10, d, e, addr * 2, 0x10, addr * 2 + 1, d, e];
        for (j, b) in frames.iter().enumerate() {
            assert_eq!((b.byte, b.address, b.read), (want[j], addr, j >= 6));
            assert_eq!(b.is_address, matches!(j, 0 | 4 | 6));
            assert_eq!(b.ack, j != 8); // controller NACKs final read byte
        }
    }
    let last = &signals.i2c[18];
    assert_eq!((last.address, last.ack), (0x50, false));
    assert!(signals.i2c.windows(2).all(|p| p[0].t_ps < p[1].t_ps));
    let meter = result(world, "meter", 6);
    assert!(meter[0] >= 8 && meter[5] == 0, "{meter:?}");
    let cycle = &signals.pwm[0];
    for (ps, ticks) in [(cycle.period_ps, meter[1]), (cycle.high_ps, meter[2])] {
        assert!((ps * 84 / 1_000_000).abs_diff(u64::from(ticks)) <= 8);
    }
    assert_eq!(&result(world, "esp_adc", 4), &[1023, 3072, 0, 4095]);
    assert_eq!(signals.analog[0].mv, Some(2476));
    assert_eq!(signals.analog[1].mv, Some(0));
    assert_eq!(signals.analog[1].samples, 6001);
}

#[test]
fn disconnected_miso_breaks_the_reply_but_not_mosi() {
    let mut env = EnvironmentManifest::from_file(example().join("env-signals.yaml")).unwrap();
    env.interconnects
        .retain(|ic| ic.config.get("role").and_then(|v| v.as_str()) != Some("miso"));
    // The injected STM32 drives both buses, the timer input and the DAC.
    let mut world = mixed_world(env, &example(), &["ctl"]);
    assert_eq!(world.node_hz("ctl"), Some(64_000_000));
    run_until(&mut world, 2_000_000_000);
    assert_eq!(result(&world, "esp_spi", 5)[4], 32);
    let conversions = result(&world, "esp_adc", 5)[4];
    run_until(&mut world, 3_000_000_000);
    assert!(result(&world, "esp_adc", 5)[4] > conversions);
    let ctl = result(&world, "ctl", 13);
    assert_eq!(ctl[12], 1);
    assert_eq!(&ctl[..4], &[0; 4]);
    assert_eq!(&result(&world, "esp_spi", 5), &[0xa5, 0x3c, 0x5a, 0xc3, 32]);
    let report = world.world_signal_report();
    assert_eq!(report.spi.len(), 4);
    assert!(report.spi.iter().all(|b| b.miso.is_none()));
    check_i2c_capture_and_adc(&world, &ctl, &report);
    assert!(report.i2c[0].t_ps > report.spi[3].t_ps);
}

#[test]
fn resolved_and_prebuilt_nodes_must_cover_the_manifest_once() {
    let root = example();
    let mut env = EnvironmentManifest::from_file(root.join("env-signals.yaml")).unwrap();
    env.nodes.truncate(1);
    env.interconnects.clear();
    let ctl = env.nodes[0].clone();
    let node = || resolve(&root, &ctl);
    let machine = || prebuild(node());
    let mut world =
        World::from_resolved_with_machines(env.clone(), vec![], vec![machine()]).unwrap();
    assert!(world.step_all()["ctl"].is_ok());

    let reject = |env, nodes, machines, reason: &str| {
        let Err(err) = World::from_resolved_with_machines(env, nodes, machines) else {
            panic!("accepted invalid inputs, expected {reason}");
        };
        assert!(err.to_string().contains(reason), "{err:#}");
    };
    reject(env.clone(), vec![], vec![], "match");
    reject(env.clone(), vec![node()], vec![machine()], "duplicate");
    reject(env.clone(), vec![], vec![machine(), machine()], "duplicate");
    let (_, hz, m) = machine();
    reject(
        env.clone(),
        vec![],
        vec![("other".into(), hz, m)],
        "unknown",
    );
    let (id, _, m) = machine();
    reject(env.clone(), vec![], vec![(id, 0, m)], "clock");
    let mut mixed = env.clone();
    let mut second = ctl.clone();
    second.id = "second".into();
    let mut unclocked = resolve(&root, &second);
    unclocked.system.cpu_hz = Some(0);
    mixed.nodes.push(second);
    reject(mixed, vec![unclocked], vec![machine()], "clock");

    env.nodes[0].profile = Some(labwired_config::NODE_PROFILE_ARDUINO_ESP32.into());
    reject(env, vec![], vec![machine()], "profile");
}

#[test]
fn timed_uart_can_and_gpio_advance_together() {
    use labwired_core::network::timed_uart::NetEventKind;
    let root = example().join("../..");
    let mut env =
        EnvironmentManifest::from_file(root.join("examples/f103-can-dashboard/world-fixed.yaml"))
            .unwrap();
    // The source toggles PA5 for each 1 ms message. Watch it both as a
    // UART marker and as the driver of a wire to the relay.
    let serial: EnvironmentManifest = serde_yaml::from_str(
        r#"
name: relay
nodes:
  - id: source
    system: configs/systems/nucleo-f401re.yaml
    firmware: crates/core/tests/fixtures/uart-chain/uart-chain-source.elf
  - id: relay
    system: configs/systems/nucleo-f401re.yaml
    firmware: crates/core/tests/fixtures/uart-chain/uart-chain-relay.elf
interconnects:
  - type: uart_network
    nodes: [source, relay]
    config:
      topology: chain
      markers: [{node: source, peripheral: gpioa, pin: 5, name: app}]
  - type: world_pwm
    nodes: [source, relay]
    config:
      bus: app
      role: pwm
      pull: down
      latency_ns: 1000
      members: [{node: source, peripheral: gpioa, pin: 5}, {node: relay, peripheral: gpioa, pin: 0}]
"#,
    )
    .unwrap();
    env.nodes.extend(serial.nodes);
    env.interconnects.extend(serial.interconnects);
    let mut world = mixed_world(env, &root, &["source", "engine"]);
    // Ten messages have reached the relay and the first 10 ms RPM frame
    // has finished before the source queues its eleventh message.
    run_until(&mut world, 10_900_000_000);
    assert_eq!(&result(&world, "relay", 6), &[10, 9, 0, 0, 0, 0]);
    let uart = world.uart_network_report(0).unwrap();
    assert!(uart
        .events
        .iter()
        .any(|e| e.kind == NetEventKind::Marker && e.node == "source"));
    let can = &world.can_bus_reports()[0];
    assert_eq!(can.totals.ok, 1, "{can:?}");
    assert_eq!(can.frames[0].id, 0x100);
    let cycle = &world.world_signal_report().pwm[0];
    assert!(
        cycle.period_ps.abs_diff(2_000_000_000) < 1_000_000,
        "{cycle:?}"
    );
    assert!(
        cycle.high_ps.abs_diff(1_000_000_000) < 1_000_000,
        "{cycle:?}"
    );
}

#[test]
fn wrong_target_address_nacks_and_no_read_occurs() {
    let world = signals(|env| {
        // Same targets and wires, first write addressed to 0x44 instead of 0x42.
        env.nodes[0].firmware = "firmware/signals-wrong-address.elf".into();
    });
    let ctl = result(&world, "ctl", 13);
    assert_eq!(&ctl[5..], &[1, 0, 1, 0, 0, 0xdf, 0xac, 1]);
    assert_eq!(&result(&world, "esp_i2c", 5), &[0; 5]);
    let report = world.world_signal_report();
    let mut missing = report.i2c.iter().filter(|b| b.address == 0x44);
    let b = missing.next().unwrap();
    assert!(b.is_address && !b.ack && !b.read && missing.next().is_none());
}

#[test]
fn unselected_spi_target_ignores_all_clocks() {
    let world = signals(|env| {
        // Connect the target's CS to a released pad instead of PA1.
        env.interconnects[0].config.get_mut("members").unwrap()[0]["pin"] = 2.into();
        env.nodes.retain(|n| n.id == "ctl" || n.id == "esp_spi");
        env.interconnects
            .retain(|ic| ic.nodes.iter().any(|id| id == "esp_spi"));
    });
    let reports = world.gpio_net_reports();
    assert_eq!(net(&reports, "clock").edges, 80);
    assert_eq!(net(&reports, "select").edges, 0);
    assert_eq!(net(&reports, "in").edges, 0);
    assert_eq!(result(&world, "esp_spi", 8)[7], 0);
    assert!(world.world_signal_report().spi.is_empty());
}

fn dac_steps(env: EnvironmentManifest) -> (Vec<Option<u16>>, Vec<u32>) {
    let mut world = World::from_manifest(env, &example()).unwrap();
    let mut levels = Vec::new();
    for us in (0..=1000).step_by(10) {
        run_until(&mut world, us * 1_000_000);
        levels.push(world.world_signal_report().analog[0].mv);
    }
    levels.dedup();
    assert_eq!(result(&world, "ctl", 1), [1]);
    assert_eq!(world.world_signal_report().analog[0].samples, 1001);
    let meter = result(&world, "meter", 6);
    assert!(meter[0] > 4, "receiver must still be converting");
    (levels, meter)
}

#[test]
fn dac_steps_reach_firmware_and_release_the_adc() {
    let env = EnvironmentManifest::from_file(example().join("env-dac.yaml")).unwrap();
    let (levels, meter) = dac_steps(env);
    assert_eq!(levels, [None, Some(0), Some(825), Some(2476), None]);
    // DAC codes 1024 and 3072 at 3300 mV round to 825 and 2476 mV.
    // The SAADC truncates mV * 4096 / (6 * 600). Its open input reads
    // zero, so the final conversion must drop even though DOR2 stays high.
    assert_eq!(&meter[1..], &[4, 0, 938, 2817, 0]);
}

#[test]
fn dac_wire_on_the_disabled_channel_never_drives_the_adc() {
    let mut env = EnvironmentManifest::from_file(example().join("env-dac.yaml")).unwrap();
    env.interconnects[0].config.get_mut("source").unwrap()["channel"] = 0.into();
    let (levels, meter) = dac_steps(env);
    assert_eq!(levels, [None]);
    assert_eq!(&meter[1..3], &[1, 0]);
}

#[test]
fn dac_release_stops_at_an_adc_without_clear_support() {
    let mut env = EnvironmentManifest::from_file(example().join("env-signals.yaml")).unwrap();
    env.nodes.retain(|n| n.id == "ctl" || n.id == "esp_adc");
    env.interconnects
        .retain(|ic| ic.r#type == "world_analog" && ic.config["name"] == "voltage");
    env.nodes[0].firmware = "firmware/dac-steps.elf".into();
    env.interconnects[0].config.get_mut("source").unwrap()["channel"] = 1.into();
    let mut world = World::from_manifest(env, &example()).unwrap();

    // The C3 accepts held inputs but cannot withdraw one. Both nodes must
    // stop before another conversion can report the stale high voltage.
    let failed = world.run_until_ps(1_000_000_000).unwrap();
    assert_eq!(failed.len(), 2);
    for r in failed.into_values() {
        let err = r.unwrap_err().to_string();
        assert!(
            err.contains("cannot release ADC input") && err.contains("esp_adc"),
            "{err}"
        );
    }
    assert_eq!(result(&world, "esp_adc", 2), [0, 3072]);
    let stopped = world.round_now_ps();
    assert_eq!(world.world_signal_report().analog[0].mv, None);
    assert!(world.step_all().values().all(Result::is_err));
    assert_eq!(world.round_now_ps(), stopped);
}

#[test]
fn analog_only_steps_and_rejects_bad_routes() {
    let mut env = EnvironmentManifest::from_file(example().join("env-signals.yaml")).unwrap();
    env.nodes.retain(|n| n.id == "ctl" || n.id == "esp_adc");
    env.interconnects.retain(|ic| ic.r#type == "world_analog");
    let mut world = World::from_manifest(env.clone(), &example()).unwrap();
    assert_eq!(world.world_signal_report().analog[0].mv, None);
    assert!(world.step_rounds(200).values().all(Result::is_ok));
    let sample = &world.world_signal_report().analog[0];
    assert_eq!(
        (sample.t_ps, sample.mv, sample.samples),
        (100_000_000, Some(825), 101)
    );
    // A channel selector cannot fall back to a GPIO level or duty cycle.
    let mut bad = env.clone();
    bad.interconnects[0].config.get_mut("source").unwrap()["peripheral"] = "gpioa".into();
    let Err(err) = World::from_manifest(bad, &example()) else {
        panic!("accepted a GPIO as a DAC channel");
    };
    assert!(format!("{err:#}").contains("no analog output"));
    for (key, channel) in [("source", 2), ("sinks", 5), ("sinks", 1)] {
        let mut bad = env.clone();
        let route = bad.interconnects[0].config.get_mut(key).unwrap();
        let endpoint = if key == "sinks" { &mut route[0] } else { route };
        endpoint["channel"] = channel.into();
        assert!(World::from_manifest(bad, &example()).is_err());
    }
}

#[test]
fn tags_are_strict_and_do_not_change_electrical_timing() {
    let env = EnvironmentManifest::from_file(example().join("env-spi.yaml")).unwrap();
    for variant in ["mode1", "mode2", "mode3", "lsb"] {
        let mut tagged = env.clone();
        for n in &mut tagged.nodes {
            n.firmware = n.firmware.replace(".elf", &format!("-{variant}.elf"));
        }
        for ic in &mut tagged.interconnects {
            let config = &mut ic.config;
            config.insert("protocol".into(), "world_spi".into());
            config.insert("bus".into(), "x".into());
            config.insert("role".into(), config["name"].clone());
            if config["role"] == "sck" {
                let mode = variant
                    .strip_prefix("mode")
                    .unwrap_or("0")
                    .parse::<u8>()
                    .unwrap();
                config.insert("mode".into(), mode.into());
                config.insert("lsb_first".into(), (variant == "lsb").into());
            }
        }
        let mut world = World::from_manifest(tagged.clone(), &example()).unwrap();
        world
            .run_until_ps(400_000_000)
            .unwrap()
            .into_values()
            .for_each(|r| r.unwrap());
        let report = world.world_signal_report();
        assert_eq!(report.spi.len(), 4);
        for (i, b) in report.spi.iter().enumerate() {
            assert_eq!(b.miso, Some(0x81 + i as u8), "{variant}");
        }
        let mut bad = tagged.clone();
        bad.interconnects[0]
            .config
            .insert("role".into(), "sda".into());
        assert!(bad.validate().is_err());
        tagged.nodes.reverse();
        tagged.interconnects.reverse();
        let mut other = World::from_manifest(tagged, &example()).unwrap();
        other.set_gpio_round_ps(50_000).unwrap();
        run_us(&mut other, 400);
        assert_eq!(other.world_signal_report(), report);
    }
}

#[test]
fn hardware_i2c_repeated_start_and_stretch_on_the_same_observer() {
    let mut env = EnvironmentManifest::from_file(example().join("env-i2c-esp32c3.yaml")).unwrap();
    env.nodes[1].firmware = "firmware/i2c-target-slow.elf".into();
    for ic in &mut env.interconnects {
        let c = &mut ic.config;
        c.insert("protocol".into(), "world_i2c".into());
        c.insert("bus".into(), "registers".into());
        c.insert("role".into(), c["name"].clone());
    }
    let mut world = World::from_manifest(env, &example()).unwrap();
    run_us(&mut world, 3000);
    assert_eq!(&result(&world, "esp", 4), &[0xde, 0xad, 0, 1]);
    let report = world.world_signal_report();
    let raw: Vec<_> = report.i2c.iter().map(|b| (b.byte, b.ack)).collect();
    assert_eq!(
        raw,
        [
            (0x84, true),
            (0x10, true),
            (0xde, true),
            (0xad, true),
            (0x84, true),
            (0x10, true),
            (0x85, true),
            (0xde, true),
            (0xad, false),
            (0xa0, false)
        ]
    );
}
