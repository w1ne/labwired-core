use labwired_config::{EnvironmentManifest, NodeConfig};
use labwired_core::system::node::NodeFirmware;
use labwired_core::world::{ResolvedWorldNode, World};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static TEMP_WORLD_SEQUENCE: AtomicU64 = AtomicU64::new(0);

struct TemporaryWorldDir(PathBuf);

impl TemporaryWorldDir {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "labwired-world-validation-{}-{}",
            std::process::id(),
            TEMP_WORLD_SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TemporaryWorldDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn write_arm_elf(path: &Path, reset_vector: u32) {
    // Minimal ELF32/EM_ARM executable with one 8-byte PT_LOAD segment at the
    // conventional Cortex-M flash base. The reset handler is caller-controlled
    // so this fixture can prove that an EM_ARM header alone is insufficient.
    let mut bytes = vec![0u8; 84 + 8];
    bytes[0..4].copy_from_slice(b"\x7fELF");
    bytes[4] = 1; // ELFCLASS32
    bytes[5] = 1; // little endian
    bytes[6] = 1; // ELF version
    bytes[16..18].copy_from_slice(&2u16.to_le_bytes()); // ET_EXEC
    bytes[18..20].copy_from_slice(&40u16.to_le_bytes()); // EM_ARM
    bytes[20..24].copy_from_slice(&1u32.to_le_bytes());
    bytes[24..28].copy_from_slice(&reset_vector.to_le_bytes());
    bytes[28..32].copy_from_slice(&52u32.to_le_bytes()); // e_phoff
    bytes[36..40].copy_from_slice(&0x0500_0000u32.to_le_bytes()); // EABI v5
    bytes[40..42].copy_from_slice(&52u16.to_le_bytes()); // e_ehsize
    bytes[42..44].copy_from_slice(&32u16.to_le_bytes()); // e_phentsize
    bytes[44..46].copy_from_slice(&1u16.to_le_bytes()); // e_phnum

    let ph = 52;
    bytes[ph..ph + 4].copy_from_slice(&1u32.to_le_bytes()); // PT_LOAD
    bytes[ph + 4..ph + 8].copy_from_slice(&84u32.to_le_bytes());
    bytes[ph + 8..ph + 12].copy_from_slice(&0x0800_0000u32.to_le_bytes());
    bytes[ph + 12..ph + 16].copy_from_slice(&0x0800_0000u32.to_le_bytes());
    bytes[ph + 16..ph + 20].copy_from_slice(&8u32.to_le_bytes());
    bytes[ph + 20..ph + 24].copy_from_slice(&8u32.to_le_bytes());
    bytes[ph + 24..ph + 28].copy_from_slice(&5u32.to_le_bytes());
    bytes[ph + 28..ph + 32].copy_from_slice(&0x1000u32.to_le_bytes());

    bytes[84..88].copy_from_slice(&0x2000_1000u32.to_le_bytes());
    bytes[88..92].copy_from_slice(&reset_vector.to_le_bytes());
    std::fs::write(path, bytes).unwrap();
}

fn temporary_arm_world(
    core: Option<&str>,
    reset_vector: u32,
) -> (TemporaryWorldDir, EnvironmentManifest) {
    let dir = TemporaryWorldDir::new();
    let core = core
        .map(|core| format!("core: {core}\n"))
        .unwrap_or_default();
    std::fs::write(
        dir.path().join("chip.yaml"),
        format!(
            "name: temporary-arm\narch: arm\n{core}flash:\n  base: 0x08000000\n  size: 64KB\nram:\n  base: 0x20000000\n  size: 16KB\nperipherals: []\n"
        ),
    )
    .unwrap();
    std::fs::write(
        dir.path().join("system.yaml"),
        "name: temporary-arm\nchip: chip.yaml\n",
    )
    .unwrap();
    write_arm_elf(&dir.path().join("firmware.elf"), reset_vector);

    (
        dir,
        EnvironmentManifest {
            schema_version: "1.0".to_string(),
            name: "temporary-arm-world".to_string(),
            nodes: vec![NodeConfig {
                id: "node".to_string(),
                system: "system.yaml".to_string(),
                firmware: "firmware.elf".to_string(),
                config_overrides: HashMap::new(),
                profile: None,
            }],
            interconnects: Vec::new(),
            cosim_models: Vec::new(),
            rf: None,
        },
    )
}

/// Minimal ELF32/EM_ARM executable with one PT_LOAD segment of `words` at
/// `load_address`.
fn write_arm_elf_words(path: &Path, load_address: u32, words: &[u32]) {
    let data_len = 4 * words.len();
    let mut bytes = vec![0u8; 84 + data_len];
    bytes[0..4].copy_from_slice(b"\x7fELF");
    bytes[4] = 1; // ELFCLASS32
    bytes[5] = 1; // little endian
    bytes[6] = 1; // ELF version
    bytes[16..18].copy_from_slice(&2u16.to_le_bytes()); // ET_EXEC
    bytes[18..20].copy_from_slice(&40u16.to_le_bytes()); // EM_ARM
    bytes[20..24].copy_from_slice(&1u32.to_le_bytes());
    bytes[24..28].copy_from_slice(&load_address.to_le_bytes()); // e_entry
    bytes[28..32].copy_from_slice(&52u32.to_le_bytes()); // e_phoff
    bytes[36..40].copy_from_slice(&0x0500_0000u32.to_le_bytes()); // EABI v5
    bytes[40..42].copy_from_slice(&52u16.to_le_bytes()); // e_ehsize
    bytes[42..44].copy_from_slice(&32u16.to_le_bytes()); // e_phentsize
    bytes[44..46].copy_from_slice(&1u16.to_le_bytes()); // e_phnum

    let ph = 52;
    bytes[ph..ph + 4].copy_from_slice(&1u32.to_le_bytes()); // PT_LOAD
    bytes[ph + 4..ph + 8].copy_from_slice(&84u32.to_le_bytes());
    bytes[ph + 8..ph + 12].copy_from_slice(&load_address.to_le_bytes());
    bytes[ph + 12..ph + 16].copy_from_slice(&load_address.to_le_bytes());
    bytes[ph + 16..ph + 20].copy_from_slice(&(data_len as u32).to_le_bytes());
    bytes[ph + 20..ph + 24].copy_from_slice(&(data_len as u32).to_le_bytes());
    bytes[ph + 24..ph + 28].copy_from_slice(&5u32.to_le_bytes());
    bytes[ph + 28..ph + 32].copy_from_slice(&0x1000u32.to_le_bytes());

    for (index, word) in words.iter().enumerate() {
        let at = 84 + 4 * index;
        bytes[at..at + 4].copy_from_slice(&word.to_le_bytes());
    }
    std::fs::write(path, bytes).unwrap();
}

/// One Cortex-M7 node on an i.MX RT-style chip: FlexSPI NOR at 0x6000_0000
/// with the boot image's Image Vector Table at +0x1000.
fn temporary_imxrt_ivt_world(ivt_words: &[u32]) -> (TemporaryWorldDir, EnvironmentManifest) {
    let dir = TemporaryWorldDir::new();
    std::fs::write(
        dir.path().join("chip.yaml"),
        "name: temporary-imxrt\narch: arm\ncore: cortex-m7\nflash:\n  base: 0x60000000\n  size: 64KB\nram:\n  base: 0x20000000\n  size: 16KB\nreset_vector_offset: 0x1000\nflash_boot_alias: false\nperipherals: []\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("system.yaml"),
        "name: temporary-imxrt\nchip: chip.yaml\n",
    )
    .unwrap();
    write_arm_elf_words(&dir.path().join("firmware.elf"), 0x6000_1000, ivt_words);

    (
        dir,
        EnvironmentManifest {
            schema_version: "1.0".to_string(),
            name: "temporary-imxrt-world".to_string(),
            nodes: vec![NodeConfig {
                id: "node".to_string(),
                system: "system.yaml".to_string(),
                firmware: "firmware.elf".to_string(),
                config_overrides: HashMap::new(),
                profile: None,
            }],
            interconnects: Vec::new(),
            cosim_models: Vec::new(),
            rf: None,
        },
    )
}

#[test]
fn world_rejects_a_direct_manifest_that_bypasses_file_validation() {
    let manifest = EnvironmentManifest {
        schema_version: "2.0".to_string(),
        name: "invalid-world".to_string(),
        nodes: Vec::new(),
        interconnects: Vec::new(),
        cosim_models: Vec::new(),
        rf: None,
    };

    let error = match World::from_manifest(manifest, Path::new(".")) {
        Ok(_) => panic!("World::from_manifest accepted an invalid direct manifest"),
        Err(error) => format!("{error:#}"),
    };

    assert!(error.contains("schema_version '2.0'"), "{error}");
}

#[test]
fn world_builds_from_browser_resolved_node_bytes_without_filesystem_access() {
    let (dir, manifest) = temporary_arm_world(Some("cortex-m3"), 0x0800_0001);
    let system: labwired_config::SystemManifest =
        serde_yaml::from_str(&std::fs::read_to_string(dir.path().join("system.yaml")).unwrap())
            .unwrap();
    let chip: labwired_config::ChipDescriptor =
        serde_yaml::from_str(&std::fs::read_to_string(dir.path().join("chip.yaml")).unwrap())
            .unwrap();
    let firmware =
        NodeFirmware::from_bytes(std::fs::read(dir.path().join("firmware.elf")).unwrap());
    drop(dir);

    let mut world = World::from_resolved(
        manifest,
        vec![ResolvedWorldNode {
            id: "node".into(),
            system,
            chip,
            firmware,
            blobs: Default::default(),
        }],
    )
    .expect("resolved browser world");

    assert_eq!(world.machines.len(), 1);
    assert_eq!(world.step_all().len(), 1);
}

/// A world node's architecture comes from its own chip descriptor, so a RISC-V
/// node runs its real CPU in a world exactly as it does on its own. This
/// replaces an earlier test that asserted the opposite: worlds used to reject
/// every non-Cortex-M node, which made a two-ESP32 topology unbuildable even
/// though the engine runs those chips individually.
#[test]
fn world_runs_riscv_nodes() {
    let manifest = EnvironmentManifest {
        schema_version: "1.0".to_string(),
        name: "riscv-world".to_string(),
        nodes: vec![
            NodeConfig {
                id: "alpha".to_string(),
                system: "configs/systems/ci-fixture-riscv-uart1.yaml".to_string(),
                firmware: "tests/fixtures/riscv-ci-fixture.elf".to_string(),
                config_overrides: HashMap::new(),
                profile: None,
            },
            NodeConfig {
                id: "beta".to_string(),
                system: "configs/systems/ci-fixture-riscv-uart1.yaml".to_string(),
                firmware: "tests/fixtures/riscv-ci-fixture.elf".to_string(),
                config_overrides: HashMap::new(),
                profile: None,
            },
        ],
        interconnects: Vec::new(),
        cosim_models: Vec::new(),
        rf: None,
    };

    let mut world = World::from_manifest(manifest, &repo_root())
        .expect("world with two RISC-V nodes must build");
    assert_eq!(world.machines.len(), 2);

    // Each node owns a CPU that actually retires instructions — the failure
    // this guards against is a world that "runs" while a node sits inert.
    for _ in 0..64 {
        for result in world.step_all().values() {
            result.as_ref().expect("node step");
        }
    }
    for id in ["alpha", "beta"] {
        assert_eq!(
            world.machines.get(id).expect("node present").total_cycles(),
            64,
            "node '{id}' did not advance",
        );
    }
}

/// Architectures the engine has no machine for must fail loudly at build time
/// rather than producing a node that silently does nothing.
#[test]
fn world_rejects_nodes_whose_chip_declares_no_known_architecture() {
    let manifest = EnvironmentManifest {
        schema_version: "1.0".to_string(),
        name: "unknown-arch-world".to_string(),
        nodes: vec![NodeConfig {
            id: "mystery".to_string(),
            system: "configs/systems/ci-fixture-unknown-arch.yaml".to_string(),
            firmware: "tests/fixtures/riscv-ci-fixture.elf".to_string(),
            config_overrides: HashMap::new(),
            profile: None,
        }],
        interconnects: Vec::new(),
        cosim_models: Vec::new(),
        rf: None,
    };

    let error = match World::from_manifest(manifest, &repo_root()) {
        Ok(_) => panic!("a node with no known chip architecture must not build"),
        Err(error) => format!("{error:#}"),
    };
    // Assert on the architecture message specifically: a missing fixture file
    // would also produce an error, and would make this test pass for the wrong
    // reason.
    assert!(
        error.contains("does not declare a known architecture"),
        "{error}"
    );
}

#[test]
fn world_rejects_non_cortex_m_arm_cores_before_constructing_a_cortex_m_machine() {
    for (name, core, expected_error) in [
        ("missing-core", None, "only Cortex-M cores are modelled"),
        // cortex-a7/cortex-a9 have an experimental native adapter now, so a
        // Cortex-A core without one stands in for the refusal path.
        (
            "cortex-a15",
            Some("cortex-a15"),
            "unsupported ARM application core 'cortex-a15'",
        ),
    ] {
        let (dir, manifest) = temporary_arm_world(core, 0x0800_0009);
        let error = match World::from_manifest(manifest, dir.path()) {
            Ok(_) => panic!("World::from_manifest accepted {name} as Cortex-M"),
            Err(error) => format!("{error:#}"),
        };

        assert!(error.contains(expected_error), "{name}: {error}");
    }
}

#[test]
fn world_rejects_an_arm_elf_without_a_cortex_m_thumb_reset_vector() {
    let (dir, manifest) = temporary_arm_world(Some("cortex-m3"), 0x0800_0010);
    let error = match World::from_manifest(manifest, dir.path()) {
        Ok(_) => panic!("World::from_manifest accepted a non-Thumb ARM firmware image"),
        Err(error) => format!("{error:#}"),
    };

    assert!(
        error.contains("does not contain a valid Cortex-M Thumb reset vector"),
        "{error}"
    );
}

#[test]
fn world_accepts_an_imxrt_flexspi_ivt_image() {
    // IVT header (tag 0xD1, version 0x40), entry 0x6000_1021 (Thumb), as a
    // stock Teensyduino image carries at FlexSPI NOR +0x1000.
    let (dir, manifest) = temporary_imxrt_ivt_world(&[
        0x4020_00D1,
        0x6000_1021,
        0,
        0,
        0,
        0,
        0,
        0,
        0xBF00_BF00,
        0xE7FE_BF00,
    ]);
    let world = match World::from_manifest(manifest, dir.path()) {
        Ok(world) => world,
        Err(error) => panic!("{error:#}"),
    };
    // The node starts at the IVT entry, as a single machine does.
    assert_eq!(world.machines["node"].get_pc(), 0x6000_1020);
}

#[test]
fn world_starts_an_rp2350_node_at_its_image_not_in_the_boot_rom() {
    // The RP2350 descriptor maps the clean-room boot ROM at address 0, whose
    // reset vector parks the core. A node must start where a single machine
    // does: at the flash image's own reset handler.
    let root = repo_root();
    let manifest = EnvironmentManifest {
        schema_version: "1.0".to_string(),
        name: "rp2350-boot".to_string(),
        nodes: vec![NodeConfig {
            id: "pico2".to_string(),
            system: "configs/systems/rp2350-zero.yaml".to_string(),
            firmware: "tests/fixtures/rp2350-zero-arduino-serial.elf".to_string(),
            config_overrides: HashMap::new(),
            profile: None,
        }],
        interconnects: Vec::new(),
        cosim_models: Vec::new(),
        rf: None,
    };
    let world = match World::from_manifest(manifest, &root) {
        Ok(world) => world,
        Err(error) => panic!("{error:#}"),
    };
    let pc = world.machines["pico2"].get_pc();
    assert!(
        (0x1000_0000..0x1040_0000).contains(&pc),
        "pc {pc:#x} is not in the flash image"
    );
}

#[test]
fn world_rejects_an_imxrt_ivt_whose_entry_is_outside_flash() {
    let (dir, manifest) = temporary_imxrt_ivt_world(&[0x4020_00D1, 0x0000_1021]);
    let error = match World::from_manifest(manifest, dir.path()) {
        Ok(_) => panic!("World::from_manifest accepted an IVT entry outside flash"),
        Err(error) => format!("{error:#}"),
    };
    assert!(
        error.contains("does not contain a valid Cortex-M Thumb reset vector"),
        "{error}"
    );
}

#[test]
fn world_rejects_riscv_firmware_for_a_cortex_m_node_before_execution() {
    let manifest = EnvironmentManifest {
        schema_version: "1.0".to_string(),
        name: "mismatched-firmware-world".to_string(),
        nodes: vec![NodeConfig {
            id: "h5".to_string(),
            system: "configs/systems/nucleo-h563zi-demo.yaml".to_string(),
            firmware: "tests/fixtures/riscv-ci-fixture.elf".to_string(),
            config_overrides: HashMap::new(),
            profile: None,
        }],
        interconnects: Vec::new(),
        cosim_models: Vec::new(),
        rf: None,
    };

    let error = match World::from_manifest(manifest, &repo_root()) {
        Ok(_) => panic!("World::from_manifest accepted RISC-V firmware for a Cortex-M node"),
        Err(error) => format!("{error:#}"),
    };

    assert!(
        error.contains("node 'h5': firmware architecture RiscV is incompatible with Cortex-M"),
        "{error}"
    );
}

/// A world steps its nodes with `World::step_all`, which runs no co-simulation
/// session. A node that declares `cosim_models` would therefore run with its
/// models silently absent, so the world refuses to build instead — through the
/// one constructor both `World::from_manifest` (the CLI environment runner)
/// and `World::from_resolved` (the browser `WasmWorld`) go through.
#[test]
fn world_refuses_a_node_that_declares_cosim_models() {
    let (dir, manifest) = temporary_arm_world(Some("cortex-m3"), 0x0800_0001);
    let system: labwired_config::SystemManifest = serde_yaml::from_str(
        r#"
name: temporary-arm
chip: chip.yaml
cosim_models:
  - id: plant
    adapter: mock
    step_ns: 100000
    inputs: {}
    outputs: { v: plant.v }
    config:
      outputs: { v: 1.0 }
  - id: probe
    adapter: mock
    step_ns: 100000
    inputs: {}
    outputs: { w: plant.w }
    config:
      outputs: { w: 2.0 }
"#,
    )
    .unwrap();
    let chip: labwired_config::ChipDescriptor =
        serde_yaml::from_str(&std::fs::read_to_string(dir.path().join("chip.yaml")).unwrap())
            .unwrap();
    let firmware =
        NodeFirmware::from_bytes(std::fs::read(dir.path().join("firmware.elf")).unwrap());
    drop(dir);

    let error = match World::from_resolved(
        manifest,
        vec![ResolvedWorldNode {
            id: "node".into(),
            system,
            chip,
            firmware,
            blobs: Default::default(),
        }],
    ) {
        Ok(_) => panic!("a world whose node declares cosim_models must not build"),
        Err(error) => format!("{error:#}"),
    };
    assert!(
        error.contains(
            "node-level co-simulation models are not supported in worlds; node 'node' declares 2"
        ),
        "{error}"
    );
}
