// LabWired - Firmware Simulation Platform
// Copyright (C) 2026 Andrii Shylenko
// SPDX-License-Identifier: MIT

//! Shared helpers for the workspace's test binaries.
//!
//! Not part of the simulator's public API.

use std::path::{Path, PathBuf};

/// Cargo's target directory for the currently running test binary.
///
/// **The target directory is not always `<workspace>/target`.** A
/// `CARGO_TARGET_DIR` env var or a `[build] target-dir` in
/// `.cargo/config.toml` moves it, which is an ordinary thing to do when the
/// build tree lives on another disk — and this repo does exactly that, one
/// bucket per worktree, so parallel builds don't collide.
///
/// Tests that hardcoded `<manifest>/../../target` broke in two different ways
/// when that happened, because the child `cargo build` they shell out to
/// *inherits* the real target dir and writes the artifact somewhere else:
///
/// * the test that asserts on the ELF failed with "ELF not found after build",
///   pointing at a path the build was never going to write, and
/// * every test that instead does `if !elf.exists() { return }` **silently
///   passed without testing anything** — which is worse, because the suite
///   still reported green.
///
/// See [`resolve_target_dir`] for the resolution order.
pub fn target_dir() -> PathBuf {
    resolve_target_dir(
        std::env::var_os("CARGO_TARGET_TMPDIR").map(PathBuf::from),
        std::env::var_os("CARGO_TARGET_DIR").map(PathBuf::from),
        std::env::current_exe().ok().as_deref(),
        &workspace_default_target_dir(),
    )
}

/// The resolution itself, with every input passed in so it can be tested
/// without touching process-wide environment state.
///
/// First hit wins:
///
/// 1. `CARGO_TARGET_TMPDIR`'s parent. Cargo sets this for every *integration*
///    test, and it is the only signal that survives a `[build] target-dir` in
///    `.cargo/config.toml` — that form never reaches the test as an env var.
/// 2. `CARGO_TARGET_DIR`. Unit tests (`src/`) get no `CARGO_TARGET_TMPDIR`,
///    so this is what covers them when the env var is what moved the dir.
/// 3. The test executable's own location, `<target>/<profile>/deps/<bin>`, for
///    unit tests under a `[build] target-dir`.
/// 4. `default` — the `<workspace>/target` layout, unchanged behaviour.
fn resolve_target_dir(
    tmpdir: Option<PathBuf>,
    target_dir_env: Option<PathBuf>,
    current_exe: Option<&Path>,
    default: &Path,
) -> PathBuf {
    if let Some(dir) = tmpdir.as_deref().and_then(Path::parent) {
        return dir.to_path_buf();
    }
    if let Some(dir) = target_dir_env {
        return dir;
    }
    if let Some(dir) = current_exe.and_then(target_dir_from_exe_path) {
        return dir;
    }
    default.to_path_buf()
}

/// `<target>/<profile>/deps/<test-binary>` → `<target>`.
///
/// Only trusted when the executable really does sit in a `deps/` directory;
/// anything else (a runner that copied the binary elsewhere) returns `None`
/// so the caller falls through to the default layout rather than guessing.
fn target_dir_from_exe_path(exe: &Path) -> Option<PathBuf> {
    let deps = exe.parent()?;
    if deps.file_name()? != "deps" {
        return None;
    }
    deps.parent()?.parent().map(PathBuf::from)
}

/// The layout cargo uses when nothing has moved it: `<workspace>/target`.
fn workspace_default_target_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target")
}

/// Whether the lane has declared that the artifact named `key` must exist.
///
/// `LABWIRED_REQUIRE_FIRMWARE` is a comma-separated list of keys, or `all`.
/// **Keyed rather than all-or-nothing on purpose**: a CI lane builds *some*
/// firmwares, not all of them, so a blanket switch would fail that lane on
/// artifacts it never intended to produce. A lane requires exactly what it
/// builds, and adding a build and adding its key is one reviewable change.
///
/// `LABWIRED_REQUIRE_IOLINK_ELFS` is the original, narrower flag, still
/// honoured for the `iolink` key so `core-iolink-station` keeps working.
pub fn firmware_is_required(key: &str) -> bool {
    if key == "iolink" && std::env::var_os("LABWIRED_REQUIRE_IOLINK_ELFS").is_some() {
        return true;
    }
    match std::env::var("LABWIRED_REQUIRE_FIRMWARE") {
        Ok(v) => required_by(&v, key),
        Err(_) => false,
    }
}

/// `all` requires everything; otherwise the key must appear in the list.
fn required_by(setting: &str, key: &str) -> bool {
    setting
        .split(',')
        .map(str::trim)
        .any(|k| k == "all" || k == key)
}

/// Decide what a missing firmware artifact means. Returns `true` when the
/// caller should skip; panics — failing the test — when firmware is required.
///
/// **Why not just fail always.** The fast workspace gate runs without an
/// `arm-none-eabi` toolchain or an STM32CubeL4 pack, so demanding cross-built
/// artifacts everywhere would make `cargo test` unrunnable for anyone without
/// the full embedded toolchain. Default is therefore skip.
///
/// **Why not just skip always.** A lane that *does* build the firmware and
/// then silently skips is reporting coverage it never had. When
/// `LABWIRED_REQUIRE_FIRMWARE` is set, a missing artifact is a hard failure,
/// so a broken cross-build cannot sail through as a green no-op.
///
/// This is the shared form of a helper that was copy-pasted into
/// `world_multichip.rs` and `world_station_services.rs`; those two copies could
/// drift apart and only one would have been updated.
pub fn skip_or_fail_missing_firmware(key: &str, what: &str, build_hint: &str) -> bool {
    decide_missing_firmware(firmware_is_required(key), what, build_hint)
}

/// The decision itself, with the env read hoisted out so both branches are
/// testable without mutating process-wide state (which would race other tests).
fn decide_missing_firmware(required: bool, what: &str, build_hint: &str) -> bool {
    if required {
        panic!(
            "{what} missing while firmware is required (LABWIRED_REQUIRE_FIRMWARE set); \
             build it: {build_hint}"
        );
    }
    eprintln!("SKIP: {what} not built; build it: {build_hint}");
    true
}

/// A `cargo` command for building a *firmware fixture*, with coverage
/// instrumentation stripped from the inherited flags.
///
/// Six tests hand-rolled this as `.env_remove("RUSTFLAGS")`, and sixteen
/// others did not — so under `cargo llvm-cov` (which exports
/// `RUSTFLAGS=-C instrument-coverage`) every uncovered cross-build died with
/// `error[E0463]: can't find crate for profiler_builtins`, because the
/// bare-metal sysroot has no profiler runtime. The coverage gate was red for
/// two months on exactly that. Instrumenting a fixture is pointless anyway:
/// its source lives outside this crate and its cycles are not part of the
/// coverage number.
///
/// Use this instead of `Command::new("cargo")` for any child build that
/// targets a firmware (`*-none-eabi*`) triple. It keeps every other flag the
/// caller set — unlike a blanket `env_remove`, which also threw away
/// `--cfg`/lint settings a lane may have passed on purpose.
pub fn fixture_cargo() -> std::process::Command {
    fixture_command("cargo")
}

/// Also scrub coverage instrumentation for fixture scripts which invoke Cargo.
pub fn fixture_command(program: &str) -> std::process::Command {
    let mut command = std::process::Command::new(program);
    for var in ["RUSTFLAGS", "CARGO_ENCODED_RUSTFLAGS"] {
        let Ok(value) = std::env::var(var) else {
            continue;
        };
        let scrubbed = scrub_coverage_flags(&value);
        if scrubbed.is_empty() {
            command.env_remove(var);
        } else {
            command.env(var, scrubbed);
        }
    }
    command
}

/// Remove `-C instrument-coverage` and `-Z coverage-options=…` from a flag
/// string, in both the space-separated (`RUSTFLAGS`) and unit-separated
/// (`CARGO_ENCODED_RUSTFLAGS`) forms, preserving the input's separators.
pub fn scrub_coverage_flags(flags: &str) -> String {
    let separator = if flags.contains('\u{1f}') {
        '\u{1f}'
    } else {
        ' '
    };
    let parts: Vec<&str> = flags.split(separator).filter(|p| !p.is_empty()).collect();
    let mut kept: Vec<&str> = Vec::with_capacity(parts.len());
    let mut i = 0;
    while i < parts.len() {
        // `-C instrument-coverage` arrives as its own two tokens.
        if matches!(parts[i], "-C" | "-Z")
            && parts
                .get(i + 1)
                .is_some_and(|next| is_coverage_option(next))
        {
            i += 2;
            continue;
        }
        if is_coverage_flag(parts[i]) {
            i += 1;
            continue;
        }
        kept.push(parts[i]);
        i += 1;
    }
    kept.join(&separator.to_string())
}

/// The value half of `-C <value>` / `-Z <value>`, including the valued forms
/// (`instrument-coverage=all`, `coverage-options=branch`).
fn is_coverage_option(value: &str) -> bool {
    let value = value.strip_prefix('=').unwrap_or(value);
    value.starts_with("instrument-coverage") || value.starts_with("coverage-options")
}

/// The fused half, e.g. `-Cinstrument-coverage`, `-C=instrument-coverage=all`
/// or `-Zcoverage-options=…`.
fn is_coverage_flag(flag: &str) -> bool {
    ["-C", "-Z"]
        .iter()
        .filter_map(|prefix| flag.strip_prefix(prefix))
        .any(is_coverage_option)
}

#[cfg(test)]
mod tests {
    use super::*;

    const DEFAULT: &str = "/workspace/target";

    fn resolve(tmpdir: Option<&str>, target_dir_env: Option<&str>, exe: Option<&str>) -> PathBuf {
        resolve_target_dir(
            tmpdir.map(PathBuf::from),
            target_dir_env.map(PathBuf::from),
            exe.map(Path::new),
            Path::new(DEFAULT),
        )
    }

    /// The regression this module exists for. A bucketed build must NOT
    /// resolve to `<workspace>/target`: the child `cargo build` writes the
    /// firmware into the bucket, so a test looking at the default layout
    /// finds nothing — and most callers respond to "nothing" by skipping.
    #[test]
    fn a_bucketed_target_dir_never_resolves_to_the_workspace_default() {
        for (tmpdir, env, exe) in [
            (Some("/bucket/tmp"), None, None),
            (None, Some("/bucket"), None),
            (None, None, Some("/bucket/debug/deps/core-abc123")),
            // All three present: they agree, and precedence must not matter.
            (
                Some("/bucket/tmp"),
                Some("/bucket"),
                Some("/bucket/debug/deps/core-abc123"),
            ),
        ] {
            let got = resolve(tmpdir, env, exe);
            assert_eq!(
                got,
                PathBuf::from("/bucket"),
                "tmpdir={tmpdir:?} env={env:?} exe={exe:?}"
            );
            assert_ne!(got, PathBuf::from(DEFAULT));
        }
    }

    /// `CARGO_TARGET_TMPDIR` wins, because it is the only input that tracks a
    /// `[build] target-dir` in `.cargo/config.toml` — that form never reaches
    /// the test as an env var, so a stale `CARGO_TARGET_DIR` must not beat it.
    #[test]
    fn cargo_target_tmpdir_outranks_the_env_var_and_the_exe_path() {
        assert_eq!(
            resolve(
                Some("/from-tmpdir/tmp"),
                Some("/from-env"),
                Some("/from-exe/debug/deps/core-abc123"),
            ),
            PathBuf::from("/from-tmpdir"),
        );
        // …and the env var still outranks the exe path.
        assert_eq!(
            resolve(
                None,
                Some("/from-env"),
                Some("/from-exe/debug/deps/core-abc")
            ),
            PathBuf::from("/from-env"),
        );
    }

    /// With nothing moved, behaviour is exactly what it was before this
    /// module existed. This is the "don't break the default" direction — the
    /// bucketed assertions above prove nothing on their own.
    #[test]
    fn an_unmoved_build_still_resolves_to_the_workspace_default() {
        assert_eq!(resolve(None, None, None), PathBuf::from(DEFAULT));
    }

    /// A binary that is not in `deps/` is not evidence about the target dir.
    /// Guessing from it would silently point tests at a sibling directory.
    #[test]
    fn an_exe_outside_deps_is_ignored_rather_than_guessed_from() {
        assert_eq!(
            resolve(None, None, Some("/somewhere/else/core-abc123")),
            PathBuf::from(DEFAULT),
        );
        assert_eq!(target_dir_from_exe_path(Path::new("/bare")), None);
    }

    /// The reason the flag is keyed. A lane builds *some* firmwares; requiring
    /// the ones it builds must not require the ones it doesn't, or turning the
    /// flag on would fail that lane on artifacts it never intended to produce.
    #[test]
    fn requiring_one_artifact_does_not_require_the_others() {
        let lane = "firmware-ci-fixture,firmware-rp2040-pio-onboarding";
        assert!(required_by(lane, "firmware-ci-fixture"));
        assert!(required_by(lane, "firmware-rp2040-pio-onboarding"));
        assert!(!required_by(lane, "firmware-nrf52840-ble"));
        assert!(!required_by(lane, "dap-firmware"));
    }

    /// `all` is the blanket opt-in, and whitespace around list entries is
    /// tolerated so a YAML-wrapped value doesn't silently match nothing.
    #[test]
    fn all_requires_everything_and_list_entries_are_trimmed() {
        assert!(required_by("all", "anything-at-all"));
        assert!(required_by(
            " firmware-ci-fixture , dap-firmware ",
            "dap-firmware"
        ));
        assert!(!required_by("", "firmware-ci-fixture"));
    }

    /// A key must match in full — a lane requiring `firmware-ci-fixture` must
    /// not accidentally require `firmware-ci-fixture-v2`, or the flag would
    /// spread to artifacts nobody opted into.
    #[test]
    fn keys_match_in_full_not_by_prefix() {
        assert!(!required_by(
            "firmware-ci-fixture",
            "firmware-ci-fixture-v2"
        ));
        assert!(!required_by(
            "firmware-ci-fixture-v2",
            "firmware-ci-fixture"
        ));
    }

    /// The default: a missing artifact skips, so the toolchain-less workspace
    /// gate stays runnable for anyone without a cross-compiler.
    #[test]
    fn a_missing_artifact_skips_when_firmware_is_not_required() {
        assert!(decide_missing_firmware(false, "an ELF", "cargo build"));
    }

    /// The point of the helper: in a lane that *builds* firmware, "missing"
    /// must fail. A lane that builds the artifact and then skips is reporting
    /// coverage it never had.
    #[test]
    #[should_panic(expected = "missing while firmware is required")]
    fn a_missing_artifact_fails_when_firmware_is_required() {
        decide_missing_firmware(true, "an ELF", "cargo build");
    }

    /// The panic has to name the artifact and how to build it — a bare
    /// "assertion failed" would send whoever hits it back into the source.
    #[test]
    fn the_failure_names_the_artifact_and_the_build_command() {
        let err = std::panic::catch_unwind(|| {
            decide_missing_firmware(true, "nRF52840 BLE tx ELF", "cargo build -p ble-tx")
        })
        .expect_err("must panic when required");
        let msg = err
            .downcast_ref::<String>()
            .expect("panic payload should be a String");
        assert!(msg.contains("nRF52840 BLE tx ELF"), "got: {msg}");
        assert!(msg.contains("cargo build -p ble-tx"), "got: {msg}");
    }

    /// The live wiring, not just the pure function: whatever cargo did to
    /// this run, the answer must contain the binary cargo is executing.
    #[test]
    fn the_live_resolution_contains_this_test_binary() {
        let exe = std::env::current_exe().expect("current_exe");
        let resolved = target_dir();
        let resolved = resolved.canonicalize().unwrap_or(resolved);
        let exe = exe.canonicalize().unwrap_or(exe);
        assert!(
            exe.starts_with(&resolved),
            "resolved target dir {resolved:?} does not contain the running binary {exe:?}"
        );
    }

    /// The exact shape `cargo llvm-cov` exports, with an unrelated flag that
    /// must survive.
    #[test]
    fn instrumentation_is_removed_and_other_flags_survive() {
        assert_eq!(
            scrub_coverage_flags("--cfg nightly -C instrument-coverage -Copt-level=1"),
            "--cfg nightly -Copt-level=1"
        );
        assert_eq!(
            scrub_coverage_flags("-Cinstrument-coverage --cfg nightly"),
            "--cfg nightly"
        );
        assert_eq!(
            scrub_coverage_flags("-Z coverage-options=branch -Zcoverage-options=region"),
            ""
        );
    }

    /// `CARGO_ENCODED_RUSTFLAGS` takes precedence over `RUSTFLAGS` and is
    /// unit-separated, so the separators have to be preserved exactly.
    #[test]
    fn the_encoded_flag_form_keeps_its_separators() {
        let encoded = "-C\u{1f}instrument-coverage\u{1f}--cfg\u{1f}nightly";
        assert_eq!(scrub_coverage_flags(encoded), "--cfg\u{1f}nightly");
    }

    /// A `-C` whose value is *not* coverage must not be swallowed.
    #[test]
    fn a_non_coverage_codegen_flag_is_kept() {
        assert_eq!(
            scrub_coverage_flags("-C instrument-coverage -C target-cpu=cortex-m4"),
            "-C target-cpu=cortex-m4"
        );
    }

    /// The valued spellings (`=all`, `=yes`, `=on`) instrument just as much as
    /// the bare flag, and a fused `-C=` carries the value too.
    #[test]
    fn valued_instrumentation_spellings_are_removed() {
        assert_eq!(
            scrub_coverage_flags("-C instrument-coverage=all --cfg nightly"),
            "--cfg nightly"
        );
        assert_eq!(
            scrub_coverage_flags("-Cinstrument-coverage=on -Copt-level=1"),
            "-Copt-level=1"
        );
        assert_eq!(scrub_coverage_flags("-C=instrument-coverage=yes"), "");
    }
}
