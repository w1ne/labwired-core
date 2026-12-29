use labwired_config::{EnvironmentManifest, NodeConfig};
use labwired_core::{
    network::ethernet::EthernetPort,
    world::{StepResults, World},
};
use std::path::Path;

#[test]
#[ignore = "make -C examples/h7-ethernet with STM32CubeH7 installed"]
fn h7_lwip_link_recovery() {
    let frames = run();
    assert_eq!(frames, run(), "packet or delivery round changed");
    // IP header without options on the two local firmware images.
    let packets = |proto| {
        frames
            .iter()
            .map(|(_, _, f)| f)
            .filter(move |f| f.len() >= 38 && f[12..15] == [8, 0, 0x45] && f[23] == proto)
    };
    assert_eq!(
        packets(17).filter(|f| f[34..38] == [0, 67, 0, 68]).count(),
        2
    );
    assert_eq!(packets(1).filter(|f| f[34] == 0).count(), 1);
    assert_eq!(
        packets(17)
            .filter(|f| f[34..38] == [0x23, 0x28, 0x23, 0x28])
            .count(),
        12
    );
    assert!(
        packets(6).any(|f| f[34..36] == 502_u16.to_be_bytes() && f.ends_with(&[3, 2, 0x12, 0x34]))
    );
    assert!(packets(6).any(|f| f[34..36] == 1883_u16.to_be_bytes()
        && f.len() >= 58
        && f[f.len() - 4..f.len() - 2] == [0x40, 2]));
}

// The deterministic bridge captures both directions at 256-round intervals.
fn run() -> Vec<(u32, u8, Vec<u8>)> {
    let nodes = ["h753", "h743"]
        .into_iter()
        .map(|id| NodeConfig {
            id: id.into(),
            system: format!("examples/h7-ethernet/{id}.yaml"),
            firmware: format!("examples/h7-ethernet/build/{id}.elf"),
            config_overrides: Default::default(),
            profile: None,
        })
        .collect();
    let env = EnvironmentManifest {
        schema_version: "1.0".into(),
        name: "h7-eth".into(),
        nodes,
        interconnects: vec![],
        cosim_models: vec![],
        rf: None,
    };
    let mut world =
        World::from_manifest(env, &Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")).unwrap();
    let (a, b) = EthernetPort::pair();
    let (c, d) = EthernetPort::pair();
    world
        .machines
        .get_mut("h753")
        .unwrap()
        .attach_ethernet("eth", a)
        .unwrap();
    world
        .machines
        .get_mut("h743")
        .unwrap()
        .attach_ethernet("eth", d)
        .unwrap();
    let start = std::time::Instant::now();
    let mut results = StepResults::new();
    let mut stage = 0;
    let mut last = [0, 0];
    let mut frames = vec![];
    for round in 1..=600_000 {
        world.step_all_into(&mut results);
        if let Some((id, e)) = results.first_error() {
            panic!("{id}: {e:?}");
        }
        if round % 256 != 0 {
            continue;
        }
        for (src, dst, id) in [(&b, &c, 0), (&c, &b, 1)] {
            while let Some(f) = src.receive() {
                assert!(f.len() >= 14);
                frames.push((round, id, f.clone()));
                assert!(dst.send(f));
            }
        }
        let status = ["h753", "h743"].map(|id| {
            let m = &world.machines[id];
            u32::from_le_bytes(m.read_memory(0x2001f000, 4).unwrap().try_into().unwrap())
        });
        if status != last {
            eprintln!("{round} {status:x?} frames={}", frames.len());
            last = status;
        }
        if status.iter().any(|&s| s >= 0x8000) {
            panic!("firmware error {status:x?}");
        }
        if stage == 0 && status == [0x10; 2] {
            b.set_link(false);
            c.set_link(false);
            assert!(!b.send(vec![0; 64]) && !c.send(vec![0; 64]));
            stage = 1;
        } else if stage == 1 && status == [0x20; 2] {
            b.set_link(true);
            c.set_link(true);
            stage = 2;
        } else if status == [0x600d; 2] {
            assert_eq!(stage, 2);
            eprintln!(
                "{} frames in {:?}, {round} rounds",
                frames.len(),
                start.elapsed()
            );
            return frames;
        }
    }
    for (id, m) in &world.machines {
        eprintln!("{id} pc={:x}", m.get_pc());
    }
    panic!("timeout {last:x?}, {} packets", frames.len());
}
