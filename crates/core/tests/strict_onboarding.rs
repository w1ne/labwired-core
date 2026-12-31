use std::fs;
use std::path::Path;
use std::path::PathBuf;

/// Chips that have an example directory but have NOT yet received an
/// io-smoke.yaml. This list is shrink-only: removing a chip from here when
/// io-smoke.yaml is added is mandatory (the test fails if an allowlisted chip
/// gains a smoke, preventing stale entries from silently accumulating).
///
/// Adding a new chip to this list is TEMPORARY. Update with a tracking comment
/// and a GitHub issue number so the debt is visible.
const SMOKE_LESS_ALLOWLIST: &[&str] = &[
    "am6234", // SK-AM62: proven by stock Zephyr hello/sync/kernel-common (examples/sk-am62/ci/test.sh); no GPIO model for an io-smoke yet
    "stm32g474re", // STM32G4 peripheral models in progress
    // The five below are proven by full-OS boots, not by an io-smoke, the way
    // am6234 is. They were never reported because the example-gap error
    // above returned first.
    "rv1103", // #1711: Luckfox Pico Mini A: Linux loader (rv1103_linux_loader.rs, cosim basket)
    "r5f52618bgfp", // #1711: EK-RX261: stock Zephyr (ek_rx261_zephyr.rs)
    "mpfs095t", // #1711: PolarFire SoC Discovery: stock Zephyr in firmware_survival.rs
    "pic32mz2048efm144", // #1711: Curiosity PIC32MZ EF: stock NuttX (curiosity_pic32mz_nuttx.rs)
    "xck26-rpu", // #1711: KV260 Cortex-R5F: stock Zephyr (kv260_r5_zephyr.rs)
    "esp32s31", // ESP-Mosaico: Espressif BSP button_led_test on the rev0 ROM (esp32s31_mosaico.rs); both are vendor files kept out of the repo, so that test skips in CI
];

#[test]
fn test_strict_board_onboarding() -> anyhow::Result<()> {
    // Locate the `core` root (where Cargo.toml is)
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    // configs/chips is invalid relative to crate root in workspace, need to go up
    // layout:
    // core/crates/core/tests/strict_onboarding.rs
    // core/configs/chips
    // So manifest_dir is .../core/crates/core
    // We need to go up two levels: ../../configs/chips
    let project_root = manifest_dir.parent().unwrap().parent().unwrap();
    let chips_dir = project_root.join("configs/chips");

    println!("Scanning for chips in: {:?}", chips_dir);

    let mut failed_boards = Vec::new();
    let mut unexpected_skips = Vec::new();
    // Track which allowlisted chips we actually saw without a smoke, so we can
    // detect when an allowlisted chip GAINS a smoke and the allowlist entry
    // becomes stale.
    let mut allowlisted_seen: std::collections::HashSet<String> = std::collections::HashSet::new();

    for entry in fs::read_dir(&chips_dir)? {
        let entry = entry?;
        let path = entry.path();

        if path.extension().and_then(|s| s.to_str()) == Some("yaml") {
            let file_stem = path.file_stem().unwrap().to_str().unwrap();

            // Skip CI fixtures or base templates if any (usually start with _)
            if file_stem.starts_with('_') || file_stem.starts_with("ci-fixture") {
                continue;
            }

            // ESP32-S3 examples (esp32s3-blinky, esp32s3-hello-world,
            // esp32s3-i2c-tmp102) use the `+esp` toolchain and live outside
            // the main workspace, with their own Cargo + .cargo/config. The
            // strict-onboarding test invokes a generic `cargo test` runner
            // that can't drive those builds, so the chip is exercised by the
            // dedicated `e2e_blinky` / `e2e_hello_world` / `e2e_i2c_tmp102`
            // tests gated on `--features esp32s3-fixtures` instead.
            // The `esp32s3` chip itself is likewise not exercised by the generic
            // smoke: its IRAM (0x40370000), where Xtensa code loads, isn't mapped
            // by configs/chips/esp32s3.yaml, and no esp32s3.yaml-compatible looping
            // Xtensa fixture exists — so the ARM `uart-ok` fixture faults at entry
            // (captured len=0) instead of reaching max_steps. Xtensa execution is
            // validated by the hw-oracle Xtensa fixtures (fixtures/xtensa-asm/*)
            // instead.
            if file_stem == "esp32s3-zero" || file_stem == "esp32s3" {
                println!(
                    "  [SKIP] {} — Xtensa covered by hw-oracle / e2e fixture tests, not strict onboarding.",
                    file_stem
                );
                continue;
            }

            // nrf52832 and esp32c3 are exercised by the tier-1 fixture /
            // silicon-validation lane (examples/tier1-fixture/<chip>), which the
            // generic cargo-driven strict-onboarding runner can't build. They
            // have no top-level `system.yaml` example yet, so a dedicated
            // io-smoke.yaml is still pending — tracked in #309 (nrf52832) and
            // #310 (esp32c3). Skip here like the esp32s3 lane above.
            if file_stem == "nrf52832" || file_stem == "esp32c3" {
                println!(
                    "  [SKIP] {} — covered by the tier-1 fixture lane; io-smoke.yaml pending (see #309/#310).",
                    file_stem
                );
                continue;
            }

            // These chips are exercised by firmware-survival/conformance tests
            // rather than strict example-directory onboarding. Do not put them
            // in SMOKE_LESS_ALLOWLIST: that list is only for chips with an
            // example directory but no io-smoke.yaml.
            if file_stem == "mkw41z4" || file_stem == "nrf5340" {
                println!(
                    "  [SKIP] {} — covered by firmware survival/conformance gates, not strict onboarding.",
                    file_stem
                );
                continue;
            }

            println!("---------------------------------------------------");
            println!("Verifying Strict Onboarding for: {}", file_stem);

            // Some boards ship a more specific smoke or share an example directory.
            // Follow the actual smoke's system manifest, never a sibling board.
            let smoke_test = match named_smoke(file_stem) {
                Some(path) => {
                    let path = project_root.join("examples").join(path);
                    anyhow::ensure!(
                        smoke_uses_chip(&path, file_stem),
                        "{} must boot configs/chips/{file_stem}.yaml",
                        path.display()
                    );
                    Some(path)
                }
                None => find_example_for_chip(project_root, file_stem)
                    .map(|dir| dir.join("io-smoke.yaml")),
            };

            if let Some(smoke_test) = smoke_test {
                println!("  Selected smoke: {}", smoke_test.display());
                if !smoke_test.exists() {
                    if SMOKE_LESS_ALLOWLIST.contains(&file_stem) {
                        // Known gap — tracked in the allowlist. Record it so the
                        // post-loop check can verify this chip is genuinely smoke-less.
                        allowlisted_seen.insert(file_stem.to_string());
                        println!(
                            "  [SKIP] {} — in SMOKE_LESS_ALLOWLIST (io-smoke.yaml not yet authored).",
                            file_stem
                        );
                        continue;
                    } else {
                        // NOT in the allowlist: every new chip must have an
                        // io-smoke.yaml the moment it lands, or be added to
                        // SMOKE_LESS_ALLOWLIST with a tracking comment.
                        println!(
                            "  [FAIL] {} — example dir present but no io-smoke.yaml \
                             and chip is NOT in SMOKE_LESS_ALLOWLIST. Add the smoke \
                             or add the chip to SMOKE_LESS_ALLOWLIST with a tracking comment.",
                            file_stem
                        );
                        failed_boards.push(format!(
                            "{} (missing io-smoke.yaml, not in allowlist)",
                            file_stem
                        ));
                        continue;
                    }
                }

                // 1.5 Build firmware if io-smoke references a workspace target output path.
                if !ensure_smoke_firmware_exists(project_root, &smoke_test)? {
                    println!("  [FAIL] Firmware build failed for {}", file_stem);
                    failed_boards.push(format!("{} (firmware build failed)", file_stem));
                    continue;
                }

                // 2. Run the smoke test in Emulator mode
                // cargo run -p labwired-cli -- test --script <path> ...
                // Host build, not a firmware cross-build: it must keep the
                // instrumentation `cargo llvm-cov` exported, or the CLI's own
                // lines drop out of the coverage number.
                let status = std::process::Command::new("cargo")
                    .current_dir(project_root)
                    .args([
                        "run",
                        "-q",
                        "-p",
                        "labwired-cli",
                        "--",
                        "test",
                        "--script",
                        smoke_test.to_str().unwrap(),
                        "--no-uart-stdout", // Keep stdout clean
                    ])
                    .status()?;

                if !status.success() {
                    println!("  [FAIL] io-smoke test failed for {}", file_stem);
                    failed_boards.push(format!("{} (smoke test failed)", file_stem));
                } else {
                    println!("  [PASS] {} is strictly onboarded.", file_stem);
                }
            } else {
                println!(
                    "  [FAIL] No example directory found matching chip '{}'.",
                    file_stem
                );
                unexpected_skips.push(file_stem.to_string());
            }
        }
    }

    if !unexpected_skips.is_empty() {
        return Err(anyhow::anyhow!(
            "Strict Board Onboarding has unexpected example gaps: {:?}",
            unexpected_skips
        ));
    }

    // Shrink-only check: if an allowlisted chip now HAS an io-smoke.yaml (it
    // passed the smoke test above and was NOT added to allowlisted_seen), it
    // must be removed from SMOKE_LESS_ALLOWLIST. Stale allowlist entries defeat
    // the purpose of the gate.
    let mut stale_allowlist: Vec<&str> = Vec::new();
    for &chip in SMOKE_LESS_ALLOWLIST {
        if !allowlisted_seen.contains(chip as &str) {
            // This chip is in the allowlist but was NOT seen as smoke-less.
            // Either it gained an io-smoke.yaml (must be removed from allowlist)
            // or its example directory no longer exists (remove from list too).
            stale_allowlist.push(chip);
        }
    }
    if !stale_allowlist.is_empty() {
        return Err(anyhow::anyhow!(
            "SMOKE_LESS_ALLOWLIST entries are stale (chip gained io-smoke.yaml or no \
             longer exists): {:?}. Remove them from the allowlist in strict_onboarding.rs.",
            stale_allowlist
        ));
    }

    if !failed_boards.is_empty() {
        return Err(anyhow::anyhow!(
            "Strict Board Onboarding Failed for: {:?}",
            failed_boards
        ));
    }

    Ok(())
}

/// The board examples predate the io-smoke.yaml naming convention or have
/// multiple probes. The manifest check above prevents borrowing a related chip.
fn named_smoke(chip: &str) -> Option<&'static str> {
    Some(match chip {
        "efr32mg22" => "cortex-m-register-smoke/efr32mg22.yaml",
        "mps3-an547" => "cortex-m-register-smoke/mps3-an547.yaml",
        "mps4-corstone320" => "cortex-m-register-smoke/mps4-corstone320.yaml",
        "imxrt1064" => "cortex-m-register-smoke/imxrt1064.yaml",
        "stm32n657x0" => "n657-stream/test.yaml",
        "efr32mg24" => "efr32mg24/firmware-smoke.yaml",
        "sixg301" => "sixg301/firmware-smoke.yaml",
        "ch32v307vct6" => "ch32v307vct6/fpu-math-smoke.yaml",
        "nrf54l05" => "nrf54l05-l10/nrf54l05-smoke.yaml",
        "nrf54l10" => "nrf54l05-l10/nrf54l10-smoke.yaml",
        "esp32s3-feather-4m" => "adafruit-feather-esp32s3/rgb-smoke.yaml",
        "esp32s3-devkitc-1-n16r8-adc" => "esp32-s3-devkitc-1-n16r8/adc-smoke.yaml",
        "esp32c6fh4" => "esp32c6-zero-m-bme280/bme280-smoke.yaml",
        "esp32c61" => "esp32c61-devkitc-1-n8r2/uart-smoke.yaml",
        // Stock Arduino/Adafruit fixture with UART, GPIO and TWI assertions.
        "atmega4809" => "arduino-nano-every-bme280/bme280-smoke.yaml",
        _ => return None,
    })
}

fn ensure_smoke_firmware_exists(project_root: &Path, smoke_test: &Path) -> anyhow::Result<bool> {
    let Some(firmware_path) = smoke_input(smoke_test, "firmware")? else {
        return Ok(true);
    };

    // Build local C and assembly guests even if a previous run left an ELF.
    let dir = smoke_test.parent().unwrap();
    if firmware_path.extension().is_some_and(|ext| ext == "elf") {
        let script = dir.join("firmware/build.sh");
        if firmware_path
            .parent()
            .is_some_and(|p| p.ends_with("target"))
            && script.is_file()
        {
            let status = labwired_core::test_support::fixture_command("bash")
                .arg(script)
                .arg(&firmware_path)
                .status()?;
            return Ok(status.success() && firmware_path.is_file());
        }
        if firmware_path.parent() == Some(dir) && dir.join("Makefile").is_file() {
            let status = labwired_core::test_support::fixture_command("make")
                .current_dir(dir)
                .arg("-B")
                .arg(firmware_path.file_name().unwrap())
                .status()?;
            return Ok(status.success() && firmware_path.is_file());
        }
    }

    // These examples stage a Cargo-built ELF at build/firmware.elf. Run
    // their checked-in build scripts even if an earlier run left a stale ELF.
    if firmware_path.ends_with("build/firmware.elf") {
        let script = smoke_test.parent().unwrap().join("ci/build.sh");
        let status = labwired_core::test_support::fixture_command("bash")
            .current_dir(project_root)
            .env("CARGO_TARGET_DIR", project_root.join("target"))
            .arg(script)
            .status()?;
        return Ok(status.success() && firmware_path.is_file());
    }

    let Ok(relative_path) = firmware_path.strip_prefix(project_root) else {
        return Ok(firmware_path.exists());
    };

    let parts: Vec<String> = relative_path
        .iter()
        .map(|p| p.to_string_lossy().to_string())
        .collect();
    let Some(target_idx) = parts.iter().position(|p| p == "target") else {
        // Firmware isn't a cargo `target/` build artifact — it's a committed,
        // pre-built fixture (e.g. tests/fixtures/*.elf produced by an external
        // toolchain like arm-none-eabi-gcc for the nRF54L15 examples). There is
        // nothing for the generic cargo runner to build; just require it to be
        // present on disk.
        return Ok(firmware_path.exists());
    };

    if parts.len() <= target_idx + 3 {
        return Ok(false);
    }

    let target = parts[target_idx + 1].clone();
    let profile = parts[target_idx + 2].clone();
    let package = parts[target_idx + 3].clone();

    // The io-smoke YAML declares `firmware: ../../target/...` — a literal
    // path, which the CLI later resolves relative to the script. That
    // contract only holds if the firmware actually lands in
    // `<project_root>/target`, and a child `cargo build` does NOT: it
    // inherits `CARGO_TARGET_DIR` (this repo buckets one target dir per
    // worktree) and writes the artifact into the bucket instead. The build
    // then succeeds, the declared path stays empty, and every chip fails
    // downstream with a bare "io-smoke test failed" that names no path.
    //
    // Pin the child build to the directory the YAML promises. Under the
    // default layout this is where cargo was going to put it anyway, so
    // nothing changes; under a bucketed run it is what makes the declared
    // path true.
    // A standalone example workspace owns the target/ beside its manifest.
    let declared_target_dir = firmware_path.ancestors().nth(3).unwrap();
    anyhow::ensure!(
        declared_target_dir.ends_with("target"),
        "invalid firmware path: {}",
        firmware_path.display()
    );
    let workspace = declared_target_dir.parent().unwrap();

    let mut args = vec![
        "build".to_string(),
        "-p".to_string(),
        package.clone(),
        "--target".to_string(),
        target,
        "--target-dir".to_string(),
        declared_target_dir.to_string_lossy().into_owned(),
    ];
    // Do not build sibling binaries which may require a different ABI
    // (the Black Pill Renode example uses hardware FP).
    if package == "firmware-f401cdu6-blackpill-demo" {
        args.extend(["--bin".to_string(), package.clone()]);
    }
    if profile == "release" {
        args.push("--release".to_string());
    }

    let package_dir_crates = project_root.join("crates").join(&package);
    let package_dir_examples = project_root.join("examples").join(&package);

    let build_dir = if workspace.join("Cargo.toml").is_file() && workspace != project_root {
        workspace.to_path_buf()
    } else if package_dir_crates.exists() {
        package_dir_crates.clone()
    } else if package_dir_examples.exists() {
        package_dir_examples.clone()
    } else {
        project_root.to_path_buf()
    };

    // Build each firmware exactly the way its own documented command does:
    // no injected RUSTFLAGS. A linker script is the crate's business and every
    // thumbv6m crate this gate builds now passes its own -Tlink.x from build.rs.
    //
    // This used to set RUSTFLAGS="-C link-arg=-Tlink.x" for thumbv6m targets.
    // Two things were wrong with it. It hid a real defect: a crate that did not
    // pass the script itself linked correctly under the gate and produced an
    // unrunnable entry-0x0 ELF for anyone building it by hand. And once
    // firmware-l073-demo started passing the script itself -- to fix exactly
    // that -- the script was passed TWICE, memory.x's MEMORY block with it, and
    // the build died on "region 'FLASH' already defined". The gate was red for
    // an unrelated reason (an undiscoverable atmega328p example), so nobody saw
    // it.
    let mut command = labwired_core::test_support::fixture_cargo();
    command.current_dir(&build_dir).args(args);

    let status = command.status()?;
    if !status.success() {
        return Ok(false);
    }

    // A successful build is not the same as the artifact being where the
    // YAML says. Check the declared path itself, so a mismatch reports here
    // — naming the path — instead of as an unexplained smoke-test failure.
    if !firmware_path.exists() {
        println!(
            "  [FAIL] build succeeded but no artifact at the path io-smoke declares: {}",
            firmware_path.display()
        );
        return Ok(false);
    }

    Ok(true)
}

// Block and inline YAML mappings express the same input paths.
fn smoke_input(smoke: &Path, key: &str) -> anyhow::Result<Option<PathBuf>> {
    let doc: serde_yaml::Value = serde_yaml::from_str(&fs::read_to_string(smoke)?)?;
    Ok(doc["inputs"][key]
        .as_str()
        .filter(|v| !v.is_empty())
        .map(|v| smoke.parent().unwrap().join(v)))
}

/// Does this example exercise `chip_name`?
///
/// Two ways an example can say so, and BOTH have to be checked:
///
/// * a local `system.yaml` naming the chip, which is the common case; or
/// * an `io-smoke.yaml` whose `inputs.system` points at a SHARED manifest
///   under `configs/systems/`, which is what an example does when its board
///   manifest is not example-local.
///
/// Only the first was checked, and the second is not hypothetical: it is how
/// `examples/arduino-nano-blinky` is wired (`inputs.system:
/// ../../configs/systems/arduino-nano.yaml`). That example has a WORKING
/// io-smoke -- it passes in 0.14s -- and the gate reported atmega328p as an
/// "unexpected example gap" purely because it could not find it, so the whole
/// test was red while the thing it gates was fine. A discovery rule that
/// cannot see a passing smoke reports the wrong failure.
///
/// The alternative fix was to add a local `system.yaml` mirroring the shared
/// one (the arrangement `examples/nrf54l15-dk` uses, whose header says it
/// exists for exactly this gate). That duplicates a board manifest to satisfy
/// a matcher, and a copy drifts; following the reference the smoke already
/// declares does not.
fn example_uses_chip(dir: &std::path::Path, chip_name: &str) -> bool {
    let smoke = dir.join("io-smoke.yaml");
    if smoke.exists() {
        return smoke_uses_chip(&smoke, chip_name);
    }
    manifest_uses_chip(&dir.join("system.yaml"), chip_name)
}

fn manifest_uses_chip(manifest: &Path, chip_name: &str) -> bool {
    fs::read_to_string(manifest).is_ok_and(|text| {
        text.lines()
            .filter_map(|line| line.trim().strip_prefix("chip:"))
            .any(|value| {
                let path = value
                    .split('#')
                    .next()
                    .unwrap_or_default()
                    .trim()
                    .trim_matches(['"', '\'']);
                Path::new(path).ends_with(format!("chips/{chip_name}.yaml"))
            })
    })
}

fn smoke_uses_chip(smoke: &Path, chip_name: &str) -> bool {
    smoke_input(smoke, "system")
        .is_ok_and(|manifest| manifest.is_some_and(|p| manifest_uses_chip(&p, chip_name)))
}

fn find_example_for_chip(root: &std::path::Path, chip_name: &str) -> Option<PathBuf> {
    // Collect every example whose system.yaml references this chip, then
    // prefer a canonical "smoke" example over richer sensor labs. The
    // strict-onboarding gate wants the simplest io-smoke per chip; sensor
    // labs (adxl345-*, ili9341-*, ssd1306-*, etc.) have their own coverage
    // and would otherwise mask the smoke-test signal here.

    let examples = root.join("examples");
    if !examples.exists() {
        return None;
    }

    let mut candidates: Vec<PathBuf> = Vec::new();
    for entry in fs::read_dir(examples).ok()? {
        let entry = entry.ok()?;
        if entry.path().is_dir() && example_uses_chip(&entry.path(), chip_name) {
            candidates.push(entry.path());
        }
    }

    if candidates.is_empty() {
        return None;
    }

    // An example that HAS an io-smoke beats one that does not. Without this,
    // a sorted-first lab with no smoke (stm32g071 -> gpio-net-buses) hid a
    // passing board smoke (nucleo-g071rb), and the gate reported the chip as
    // smoke-less while a smoke for it sat in the tree.
    if candidates.iter().any(|p| p.join("io-smoke.yaml").exists()) {
        candidates.retain(|p| p.join("io-smoke.yaml").exists());
    }

    // Preferred canonical names (in order): demo-blinky for STM32F1, the
    // HIL displacement showcase for H5, then any *-blinky/hello-world
    // before sensor labs (whose io-smokes need richer external state).
    let preferred_substrings = [
        "demo-blinky",
        "hil-displacement-showcase",
        "blinky",
        "hello-world",
        "rp2040-pio-onboarding",
    ];
    for needle in &preferred_substrings {
        if let Some(pick) = candidates.iter().find(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .map(|s| s.contains(needle))
                .unwrap_or(false)
        }) {
            return Some(pick.clone());
        }
    }

    // No preferred match — sort by directory name so results are
    // deterministic across machines (read_dir isn't ordered on Linux).
    candidates.sort();
    candidates.into_iter().next()
}
