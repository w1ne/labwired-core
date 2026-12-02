// SPDX-License-Identifier: MIT
// Actual CC2538 guest and behavioral peer through the existing generic World.
use labwired_config::EnvironmentManifest;
use labwired_core::peripherals::ieee802154_air::{fcs, RxFilter};
use labwired_core::world::World;
use serde_json::json;
use std::path::Path;

fn frame(dst: u8) -> Vec<u8> {
    let mut b = vec![
        0x61, 0xdc, 0x5a, 0xcd, 0xab, dst, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0,
    ];
    b.extend_from_slice(b"ping");
    b.extend_from_slice(&fcs(&b).to_le_bytes());
    b
}

fn advance(world: &mut World, ns: u64) {
    for _ in 0..250 {
        if world.node_time_ns("guest").unwrap() >= ns {
            return;
        }
        for result in world.step_all().into_values() {
            result.unwrap();
        }
    }
    assert!(
        world.node_time_ns("guest").unwrap() >= ns,
        "World did not reach requested time"
    );
}

fn mailbox(world: &World) -> Vec<u32> {
    (0..6)
        .map(|offset| {
            u32::from_le_bytes(std::array::from_fn(|i| {
                world.machines["guest"]
                    .read_u8(0x20000000 + offset * 4 + i as u64)
                    .unwrap()
            }))
        })
        .collect()
}

fn scenario(root: &Path, elf: &Path, kind: &str) {
    let yaml = format!(
        r#"schema_version: "1.0"
name: native-radio-reference
nodes:
  - id: guest
    system: configs/systems/cc2538dk.yaml
    firmware: {}
interconnects:
  - type: ieee802154_air
    nodes: [guest]
"#,
        serde_json::to_string(&elf.to_str().unwrap()).unwrap()
    );
    let manifest: EnvironmentManifest = serde_yaml::from_str(&yaml).unwrap();
    let mut world = World::from_manifest(manifest, root).unwrap();
    let guest = world.ieee802154_report().unwrap().firmware["guest"];
    let peer = world
        .ieee802154_register_behavioral(
            "peer",
            RxFilter {
                listening: true,
                channel: 11,
                frame_filter: true,
                accept_types: 0x0f,
                max_frame_version: 1,
                autoack: true,
                pan_id: 0xabcd,
                ext_addr: [1, 0, 0, 0, 0, 0, 0, 0],
                ..Default::default()
            },
        )
        .unwrap();
    if kind == "recovery" {
        world
            .ieee802154_add_interference_window(11, 0, 3_000_000)
            .unwrap();
    }
    advance(&mut world, 1_000_000);
    assert_eq!(
        mailbox(&world)[0],
        0x52454144,
        "firmware did not initialize"
    );
    let mut request = frame(if kind == "wrong_address" { 3 } else { 2 });
    if kind == "bad_crc" {
        *request.last_mut().unwrap() ^= 1;
    }
    world
        .ieee802154_transmit(
            "peer",
            if kind == "wrong_channel" { 16 } else { 11 },
            request.clone(),
        )
        .unwrap();
    let mut blocked_mailbox = None;
    if kind == "recovery" {
        advance(&mut world, 5_000_000);
        blocked_mailbox = Some(mailbox(&world));
        assert!(world.ieee802154_receive("peer", 0).unwrap().is_empty());
        world.ieee802154_transmit("peer", 11, request).unwrap();
    }
    advance(
        &mut world,
        if kind == "recovery" {
            15_000_000
        } else {
            10_000_000
        },
    );
    let received = world.ieee802154_receive("peer", 0).unwrap();
    let report = world.ieee802154_report().unwrap();
    println!(
        "{}",
        json!({"case":kind,"mailbox":mailbox(&world),
        "blocked_mailbox":blocked_mailbox,"native_cycles":world.machines["guest"].total_cycles(),
        "world_time_ns":report.time_ns,"frames":report.frames.len(),"received":received.len(),
        "node_roles":{"guest":guest,"peer":peer},"pending_evictions":report.pending_evictions,
        "interference_drops":report.interference_drops})
    );
    for f in report.frames {
        let hex = f
            .mpdu
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>();
        println!(
            "{}",
            json!({"case":kind,"sequence":f.seq,"source":f.source,"channel":f.channel,
            "start_ns":f.start_ns,"end_ns":f.end_ns,"mpdu_hex":hex,
            "dropped_by_interference":f.dropped_by_interference})
        );
    }
}
fn main() {
    let args: Vec<_> = std::env::args().collect();
    assert_eq!(
        args.len(),
        3,
        "usage: ieee802154_mixed_reference CORE_ROOT FIRMWARE_ELF"
    );
    for case in [
        "valid",
        "wrong_channel",
        "wrong_address",
        "bad_crc",
        "recovery",
    ] {
        scenario(Path::new(&args[1]), Path::new(&args[2]), case);
    }
}
