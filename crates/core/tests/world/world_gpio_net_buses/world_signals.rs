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
