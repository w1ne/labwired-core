// SPDX-License-Identifier: MIT
use super::*;

fn signals(edit: impl FnOnce(&mut EnvironmentManifest)) -> World {
    let mut env = EnvironmentManifest::from_file(example().join("env-signals.yaml")).unwrap();
    edit(&mut env);
    let mut world = World::from_manifest(env, &example()).unwrap();
    for (id, r) in world.run_until_ps(3_000_000_000).unwrap() {
        r.unwrap_or_else(|e| panic!("node {id}: {e:?}"));
    }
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
    assert_eq!(&ctl[5..12], &[0, 0, 1, 0xde, 0xad, 0xdf, 0xac]);
    assert_eq!(&result(&world, "esp_i2c", 5), &[2, 0xde, 0xad, 4, 2]);
    // TXIS preloads one more byte when byte two enters the shift register.
    // The final NACK leaves that third byte queued, never on the wire.
    assert_eq!(&result(&world, "other", 5), &[2, 0xdf, 0xac, 4, 3]);
    assert_eq!(net(&reports, "clock").edges, 80); // includes deselected clocks
    assert_eq!(net(&reports, "select").protocol, Some("world_spi"));
    assert!(!signals.truncated);
    assert_eq!(signals.spi.len(), 4);
    for (i, b) in signals.spi.iter().enumerate() {
        assert_eq!(b.cs, "select");
        assert_eq!(b.miso, Some(0x81 + i as u8));
        assert_eq!(b.mosi, Some([0xa5, 0x3c, 0x5a, 0xc3][i]));
    }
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
    assert!(signals.spi.windows(2).all(|p| p[0].t_ps < p[1].t_ps));
    assert!(signals.i2c.windows(2).all(|p| p[0].t_ps < p[1].t_ps));
    let meter = result(&world, "meter", 6);
    assert!(meter[0] >= 8 && meter[5] == 0, "{meter:?}");
    let cycle = &signals.pwm[0];
    for (ps, ticks) in [(cycle.period_ps, meter[1]), (cycle.high_ps, meter[2])] {
        assert!((ps * 84 / 1_000_000).abs_diff(u64::from(ticks)) <= 8);
    }
    assert_eq!(&result(&world, "esp_adc", 4), &[1023, 3072, 0, 4095]);
    assert_eq!(signals.analog[0].mv, Some(2476));
    assert_eq!(signals.analog[1].mv, Some(0));
    assert_eq!(signals.analog[1].samples, 6001);
}

#[test]
fn disconnected_miso_breaks_the_reply_but_not_mosi() {
    let world = signals(|env| {
        env.interconnects
            .retain(|ic| ic.config.get("role").and_then(|v| v.as_str()) != Some("miso"));
    });
    let ctl = result(&world, "ctl", 13);
    assert_eq!(ctl[12], 1);
    assert_eq!(&ctl[..4], &[0; 4]);
    assert_eq!(&result(&world, "esp_spi", 5), &[0xa5, 0x3c, 0x5a, 0xc3, 32]);
    let report = world.world_signal_report();
    assert_eq!(report.spi.len(), 4);
    assert!(report.spi.iter().all(|b| b.miso.is_none()));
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
