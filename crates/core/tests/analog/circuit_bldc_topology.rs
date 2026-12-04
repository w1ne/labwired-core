// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

//! The inverter and the three-lead winding are different circuit elements.
//! These generic ideal-switch fixtures test connectivity, not a particular
//! motor, gate-driver IC, semiconductor technology, or PWM performance.
use labwired_config::{ChipDescriptor, EnvironmentManifest, SystemManifest};
use labwired_core::bus::MotorSnapshot;
use labwired_core::cosim::CosimSignalValue;
use labwired_core::system::node::NodeFirmware;
use labwired_core::world::{ResolvedWorldNode, World};
use std::path::Path;

// A valid Cortex-M image is required by World. A zero logic supply keeps it in
// reset; this test deliberately controls the circuit boundary independently.
fn firmware() -> Vec<u8> {
    let mut image = vec![0; 94];
    image[0..7].copy_from_slice(b"\x7fELF\x01\x01\x01");
    for (offset, value) in [(16, 2u16), (18, 40), (40, 52), (42, 32), (44, 1)] {
        image[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
    }
    for (offset, value) in [
        (20, 1u32),
        (24, 0x08000009),
        (28, 52),
        (36, 0x05000000),
        (52, 1),
        (56, 84),
        (60, 0x08000000),
        (64, 0x08000000),
        (68, 10),
        (72, 10),
        (76, 5),
        (80, 4),
        (84, 0x20001000),
        (88, 0x08000009),
    ] {
        image[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }
    image[92..94].copy_from_slice(&0xe7feu16.to_le_bytes()); // B .
    image
}

fn bench(phase_nodes: [&str; 3], powered: bool) -> World {
    let system: SystemManifest = serde_yaml::from_str(
        r#"
name: independent-three-lead-machine
chip: stm32f401
external_devices:
  - id: M1
    type: bldc-motor
    connection: gpio
    config:
      armature: circuit
      resistance_ohm: 0.35
      inductance_h: 0.00018
      torque_constant_nm_per_a: 0.04
      back_emf_constant_v_per_rad_s: 0.04
      rotor_inertia_kg_m2: 0.0000001
      viscous_friction_nm_per_rad_s: 0
      load_torque_nm: 0
      encoder_cpr: 2048
      pole_pairs: 7
"#,
    )
    .unwrap();
    let mut inputs = String::new();
    let mut outputs = String::from("      logic: node.mcu.board.power.vdd_volts\n");
    let mut sources = String::new();
    let mut probes = String::from("        logic: v(logic)\n        enable_voltage: v(enable)\n        battery_current: i(Vbat)\n        dc_bus: v(dc)\n        freewheel_high_v: i(Dvh)\n        freewheel_low_w: i(Dwl)\n");
    let mut netlist = String::from("Vlogic logic 0 dc 0\nVbat battery 0 dc 6\n");
    if powered {
        netlist.push_str("Rsource battery dc 0.2\n");
    } else {
        // A disconnected DC+ terminal has only an explicit numerical leak.
        // It is not replaced by a descriptor's nominal supply voltage.
        netlist.push_str("Rleak_dc dc 0 1e9\n");
    }
    for control in ["uh", "ul", "vh", "vl", "wh", "wl", "enable"] {
        inputs.push_str(&format!("      {control}: ui.{control}\n"));
        sources.push_str(&format!("        {control}: V{control}\n"));
        netlist.push_str(&format!("V{control} {control} 0 dc 0\n"));
    }
    // Each branch conducts only with both gate and ENABLE high. The two
    // series ideal switches total 0.01 ohm when on; the reverse path remains
    // available when disabled. This is not a GaN or silicon device model.
    for terminal in ["u", "v", "w"] {
        netlist.push_str(&format!(
            "S{terminal}h dc {terminal}hi {terminal}h 0 vt=1.65 vh=0 ron=0.005 roff=1e12\n\
             S{terminal}he {terminal}hi {terminal} enable 0 vt=1.65 vh=0 ron=0.005 roff=1e12\n\
             S{terminal}l {terminal} {terminal}lo {terminal}l 0 vt=1.65 vh=0 ron=0.005 roff=1e12\n\
             S{terminal}le {terminal}lo 0 enable 0 vt=1.65 vh=0 ron=0.005 roff=1e12\n\
             D{terminal}h {terminal} dc Dfree\nD{terminal}l 0 {terminal} Dfree\n"
        ));
    }
    netlist.push_str(".model Dfree D (IS=1e-12 N=1 RS=0.01)\n");
    // Only these three graph connections join stage and motor. Labels and
    // current routes stay fixed when the external wires are exchanged.
    for (phase, terminal) in ["a", "b", "c"].into_iter().zip(phase_nodes) {
        inputs.push_str(&format!(
            "      emf_{phase}: node.mcu.board.motor.M1.phase_{phase}_back_emf_v\n"
        ));
        outputs.push_str(&format!(
            "      current_{phase}: node.mcu.board.motor.M1.phase_{phase}_current_a\n"
        ));
        sources.push_str(&format!("        emf_{phase}: Vemf_{phase}\n"));
        probes.push_str(&format!("        current_{phase}: i(L{phase})\n"));
        netlist.push_str(&format!("R{phase} {terminal} {phase}r 0.35\nL{phase} {phase}r {phase}l 0.00018\nVemf_{phase} {phase}l star dc 0\n"));
    }
    let deck = netlist
        .lines()
        .map(|line| format!("        {line}\n"))
        .collect::<String>();
    let manifest: EnvironmentManifest = serde_yaml::from_str(&format!(
        "name: inverter-and-winding\nnodes:\n  - {{id: mcu, system: mcu.yaml, firmware: mcu.elf}}\ncosim_models:\n  - id: circuit\n    adapter: analog\n    step_ns: 1000\n    inputs:\n{inputs}    outputs:\n{outputs}    config:\n      substeps: 1\n      netlist_text: |\n{deck}      sources:\n{sources}      probes:\n{probes}"
    )).unwrap();
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let chip = ChipDescriptor::from_file(root.join("configs/chips/stm32f401.yaml")).unwrap();
    World::from_resolved(
        manifest,
        vec![ResolvedWorldNode {
            id: "mcu".into(),
            system,
            chip,
            firmware: NodeFirmware::from_bytes(firmware()),
            blobs: Default::default(),
        }],
    )
    .unwrap()
}

fn control(world: &mut World, signal: &str, voltage: f64) {
    world
        .set_cosim_signal(&format!("ui.{signal}"), CosimSignalValue::F64(voltage))
        .unwrap();
}
fn drive(world: &mut World, enabled: bool) {
    for (signal, voltage) in [
        ("wh", 3.3),
        ("vl", 3.3),
        ("enable", if enabled { 3.3 } else { 0.0 }),
    ] {
        control(world, signal, voltage);
    }
}
fn run(world: &mut World, target_ns: u64) {
    let results = world.run_until_ps(target_ns * 1000).unwrap();
    assert!(results.values().all(Result::is_ok), "{results:?}");
    assert_eq!(world.cosim_status().unwrap().completed_time_ns, target_ns);
}
fn motor(world: &World) -> MotorSnapshot {
    world.machines["mcu"].motor_snapshots().remove(0)
}
fn probe(world: &World, name: &str) -> f64 {
    let channel = world
        .analog_channels()
        .iter()
        .position(|c| c.name == format!("circuit.{name}"))
        .unwrap();
    f64::from(
        world
            .analog_trace_snapshot(0)
            .samples
            .last()
            .unwrap()
            .values[channel],
    )
}
fn no_drive(world: &World) {
    let snapshot = motor(world);
    assert!(snapshot.speed_rpm.abs() < 1e-3, "{snapshot:?}");
    assert!(
        snapshot
            .phase_currents_a
            .unwrap()
            .iter()
            .all(|i| i.abs() < 1e-7),
        "{snapshot:?}"
    );
    assert_eq!(snapshot.control_state, "circuit");
    assert_eq!(snapshot.current_a, None);
}

#[test]
fn exchanging_two_phase_wires_reverses_initial_torque_with_identical_controls() {
    let mut normal = bench(["u", "v", "w"], true);
    let mut swapped = bench(["u", "w", "v"], true);
    for world in [&mut normal, &mut swapped] {
        drive(world, true);
        run(world, 50_000);
    }
    let a = motor(&normal);
    let b = motor(&swapped);
    assert!(a.speed_rpm > 1.0 && b.speed_rpm < -1.0, "{a:?} {b:?}");
    assert!(a.torque_nm > 0.0 && b.torque_nm < 0.0, "{a:?} {b:?}");
    let ia = a.phase_currents_a.unwrap();
    let ib = b.phase_currents_a.unwrap();
    assert!(ia[1] < -0.1 && ia[2] > 0.1, "{ia:?}");
    assert!(ib[1] > 0.1 && ib[2] < -0.1, "{ib:?}");
    for currents in [ia, ib] {
        assert!(currents.iter().sum::<f64>().abs() < 1e-8, "{currents:?}");
    }
}

#[test]
fn disconnected_energized_phase_has_no_inferred_drive() {
    // Disconnect V, one of this static vector's two energized leads. Opening
    // a different phase during arbitrary rotation is not claimed to stop it.
    let mut world = bench(["u", "open_motor_v", "w"], true);
    drive(&mut world, true);
    run(&mut world, 50_000);
    no_drive(&world);
}

#[test]
fn disconnected_bus_and_disabled_stage_cannot_create_drive_energy() {
    for (powered, enabled) in [(false, true), (true, false)] {
        let mut world = bench(["u", "v", "w"], powered);
        drive(&mut world, enabled);
        run(&mut world, 50_000);
        no_drive(&world);
    }
}

#[test]
fn disabling_stage_preserves_winding_current_and_reverse_power_path() {
    let mut world = bench(["u", "v", "w"], true);
    drive(&mut world, true);
    run(&mut world, 50_000);
    let before = motor(&world).phase_currents_a.unwrap();
    assert!(probe(&world, "battery_current") < -0.1);
    control(&mut world, "enable", 0.0);
    run(&mut world, 51_000);
    let command_low = motor(&world).phase_currents_a.unwrap();
    assert!(probe(&world, "enable_voltage").abs() < 1e-6);
    // Voltage-controlled contacts sample the previous analog endpoint. The
    // first boundary carries the low command; the next solves the open stage.
    run(&mut world, 52_000);
    let after = motor(&world).phase_currents_a.unwrap();
    assert!(
        (command_low[2] - before[2]).abs() < 0.05,
        "{before:?} -> {command_low:?}"
    );
    assert!(
        after[2] > 0.1 && after[2] < command_low[2] && (after[2] - command_low[2]).abs() < 0.1,
        "{before:?} -> {command_low:?} -> {after:?}"
    );
    assert!(probe(&world, "freewheel_high_v") > 0.1);
    assert!(probe(&world, "freewheel_low_w") > 0.1);
    // Positive i(Vbat) enters its positive terminal: the independently solved
    // supply absorbs energy. No motor-side bus-current estimate is involved.
    assert!(probe(&world, "battery_current") > 0.1);
    assert_eq!(motor(&world).current_a, None);
}
