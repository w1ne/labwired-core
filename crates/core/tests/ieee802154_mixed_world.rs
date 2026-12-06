// SPDX-License-Identifier: MIT
//! Real CC2538 guest + behavioral endpoint through the generic World.
//! The oracle checks native SRAM and exact air bytes/timing; no guest PASS log
//! is used as the sole evidence.
use labwired_config::EnvironmentManifest;
use labwired_core::peripherals::ieee802154_air::{fcs, RxFilter, TURNAROUND_NS};
use labwired_core::world::World;
use std::path::PathBuf;

const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
const ENV: &str = r#"
schema_version: "1.0"
name: mixed-radio
nodes:
  - id: guest
    system: configs/systems/cc2538dk.yaml
    firmware: tests/fixtures/ieee802154-mixed/cc2538-mixed.elf
interconnects:
  - type: ieee802154_air
    nodes: [guest]
"#;

fn make_frame(dst: u8, src: u8, payload: &[u8]) -> Vec<u8> {
    let mut bytes = vec![
        0x61, 0xdc, 0x5a, 0xcd, 0xab, dst, 0, 0, 0, 0, 0, 0, 0, src, 0, 0, 0, 0, 0, 0, 0,
    ];
    bytes.extend_from_slice(payload);
    bytes.extend_from_slice(&fcs(&bytes).to_le_bytes());
    bytes
}

fn advance(world: &mut World, ns: u64) {
    for _ in 0..200 {
        if world.node_time_ns("guest").unwrap() >= ns {
            return;
        }
        let results = world.step_all();
        assert_eq!(results.len(), 1);
        results.into_values().next().unwrap().unwrap();
    }
    assert!(
        world.node_time_ns("guest").unwrap() >= ns,
        "world time failed to reach {ns}"
    );
}

fn word(world: &World, offset: u64) -> u32 {
    let machine = &world.machines["guest"];
    u32::from_le_bytes(std::array::from_fn(|i| {
        machine.read_u8(0x20000000 + offset * 4 + i as u64).unwrap()
    }))
}

#[test]
fn actual_guest_and_behavioral_endpoint_exchange_bytes_and_reject_faults() {
    for case in ["valid", "wrong_channel", "wrong_address", "bad_crc"] {
        let manifest: EnvironmentManifest = serde_yaml::from_str(ENV).unwrap();
        let mut world = World::from_manifest(manifest, &PathBuf::from(ROOT)).unwrap();
        let guest_index = world.ieee802154_report().unwrap().firmware["guest"];
        assert_eq!(
            world
                .ieee802154_register_behavioral(
                    "peer",
                    RxFilter {
                        listening: true,
                        channel: 11,
                        frame_filter: true,
                        max_frame_version: 1,
                        accept_types: 0x0f,
                        autoack: true,
                        pan_id: 0xabcd,
                        ext_addr: [1, 0, 0, 0, 0, 0, 0, 0],
                        ..Default::default()
                    }
                )
                .unwrap(),
            1
        );
        advance(&mut world, 1_000_000);
        assert_eq!(word(&world, 0), 0x52454144, "{case}");
        let mut request = make_frame(if case == "wrong_address" { 3 } else { 2 }, 1, b"ping");
        if case == "bad_crc" {
            *request.last_mut().unwrap() ^= 1;
        }
        let request_end = world
            .ieee802154_transmit(
                "peer",
                if case == "wrong_channel" { 16 } else { 11 },
                request.clone(),
            )
            .unwrap();
        assert!(world.ieee802154_receive("peer", 0).unwrap().is_empty());
        advance(&mut world, 10_000_000);
        let received = world.ieee802154_receive("peer", 0).unwrap();
        let report = world.ieee802154_report().unwrap();
        assert_eq!(report.pending_evictions, 0);
        assert_eq!(report.frames[0].mpdu, request);
        assert!(world.ieee802154_receive("peer", 0).unwrap().is_empty());
        if case == "valid" {
            assert_eq!(word(&world, 0), 0x50415353);
            assert_eq!(word(&world, 1), 1);
            assert_eq!(word(&world, 2), 0x5a);
            assert_ne!(word(&world, 3) & 0x80, 0);
            assert_eq!(word(&world, 4), 0x50494e47);
            assert_eq!(word(&world, 5), 0x504f4e47);
            assert_eq!(received.len(), 2);
            let ack = &received[0];
            let reply = &received[1];
            assert_eq!(ack.source, guest_index);
            assert_eq!(ack.mpdu, vec![2, 0, 0x5a, 0x67, 0x48]);
            assert_eq!(ack.start_ns, request_end + TURNAROUND_NS);
            assert_eq!(reply.source, guest_index);
            assert_eq!(reply.mpdu, make_frame(1, 2, b"pong"));
            assert!(reply.start_ns >= ack.end_ns);
            assert_eq!(report.frames.len(), 4);
            assert_eq!(report.frames[3].source, 1);
            assert_eq!(report.frames[3].start_ns, reply.end_ns + TURNAROUND_NS);
        } else {
            assert!(received.is_empty());
            assert_eq!(report.frames.len(), 1);
            if case == "bad_crc" {
                assert_eq!(word(&world, 0), 0x42414421);
                assert_eq!(word(&world, 1), 1);
                assert_eq!(word(&world, 3) & 0x80, 0);
            } else {
                assert_eq!(word(&world, 0), 0x52454144);
                assert_eq!(word(&world, 1), 0);
            }
        }
        assert!(world.ieee802154_transmit("guest", 11, vec![0; 5]).is_err());
        assert!(world
            .ieee802154_register_behavioral("late", Default::default())
            .is_err());
    }
}

#[test]
fn incompatible_media_and_duplicate_nodes_are_refused() {
    let root = PathBuf::from(ROOT);
    let duplicate = ENV.replace("nodes: [guest]", "nodes: [guest, guest]");
    let mixed = format!("{ENV}  - type: ble_air\n    nodes: [guest]\n");
    for yaml in [duplicate, mixed] {
        let manifest: EnvironmentManifest = serde_yaml::from_str(&yaml).unwrap();
        assert!(World::from_manifest(manifest, &root).is_err());
    }
}

#[test]
fn native_connectivity_recovers_after_declared_interference() {
    let root = PathBuf::from(ROOT);
    let manifest: EnvironmentManifest = serde_yaml::from_str(ENV).unwrap();
    let mut world = World::from_manifest(manifest, &root).unwrap();
    world
        .ieee802154_register_behavioral(
            "peer",
            RxFilter {
                listening: true,
                channel: 11,
                frame_filter: true,
                max_frame_version: 1,
                accept_types: 0x0f,
                autoack: true,
                pan_id: 0xabcd,
                ext_addr: [1, 0, 0, 0, 0, 0, 0, 0],
                ..Default::default()
            },
        )
        .unwrap();
    world
        .ieee802154_add_interference_window(11, 0, 3_000_000)
        .unwrap();
    advance(&mut world, 1_000_000);
    assert_eq!(word(&world, 0), 0x52454144);
    assert!(world
        .ieee802154_add_interference_window(11, 30_000_000, 31_000_000)
        .is_err());
    let request = make_frame(2, 1, b"ping");
    world
        .ieee802154_transmit("peer", 11, request.clone())
        .unwrap();
    advance(&mut world, 5_000_000);
    assert_eq!(
        word(&world, 0),
        0x52454144,
        "guest did not receive blocked ping"
    );
    assert_eq!(word(&world, 1), 0);
    assert!(world.ieee802154_receive("peer", 0).unwrap().is_empty());
    let blocked = world.ieee802154_report().unwrap();
    assert_eq!(blocked.interference_drops, 1);
    assert_eq!(blocked.pending_evictions, 0);
    assert_eq!(blocked.frames.len(), 1);
    assert!(blocked.frames[0].dropped_by_interference);
    let retry_end = world.ieee802154_transmit("peer", 11, request).unwrap();
    advance(&mut world, 15_000_000);
    assert_eq!(word(&world, 0), 0x50415353);
    assert_eq!(word(&world, 1), 1);
    assert_eq!(word(&world, 4), 0x50494e47);
    assert_eq!(word(&world, 5), 0x504f4e47);
    let received = world.ieee802154_receive("peer", 0).unwrap();
    assert_eq!(received.len(), 2);
    assert_eq!(received[0].start_ns, retry_end + TURNAROUND_NS);
    assert_eq!(received[1].mpdu, make_frame(1, 2, b"pong"));
    let recovered = world.ieee802154_report().unwrap();
    assert_eq!(recovered.interference_drops, 1);
    assert_eq!(recovered.pending_evictions, 0);
    assert_eq!(recovered.frames.len(), 5);
    assert!(recovered.frames[1..]
        .iter()
        .all(|f| !f.dropped_by_interference));
    println!("recovery: first ping suppressed, no ACK, retry delivered, native pong and both ACKs, {} ns final time", recovered.time_ns);
}
