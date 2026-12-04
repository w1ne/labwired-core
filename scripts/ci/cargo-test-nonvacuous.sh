#!/usr/bin/env bash
#
# LabWired - Firmware Simulation Platform
# Copyright (C) 2026 Andrii Shylenko
#
# This software is released under the MIT License.
# See the LICENSE file in the project root for full license information.
#
# ─────────────────────────────────────────────────────────────────────────────
# A `cargo test` wrapper that refuses to report green for a test target which
# EXECUTES zero tests under the invocation it was handed.
#
# THE FAILURE THIS EXISTS FOR. A libtest binary with no tests prints
#
#     running 0 tests
#     test result: ok. 0 passed; 0 failed; 0 ignored; ...
#
# and exits 0. To CI, and to a human reading a green tick, that is
# indistinguishable from a suite that ran and passed. `crates/core/tests/` is
# full of files whose whole body sits behind `#![cfg(feature = "...")]`; built
# without the feature each one compiles to an empty binary and reports success.
# `board_batch_width` (3 tests) and `census_probe` (3 tests) were both caught
# doing this by accident rather than by a gate.
#
# THE SECOND WAY TO EXECUTE NOTHING. A binary can hold plenty of tests and
# still run none of them, because every one is `#[ignore]`d. libtest prints
#
#     running 0 tests
#     test result: ok. 0 passed; 0 failed; 10 ignored; ...
#
# and exits 0 — the same green tick, one word apart. `esp32c3_walk_differential`
# was in exactly that state: 11 tests, 10 ignored, named in one merge-gating
# core-ci lane with no harness arguments, so the lane executed 1 of 11 and
# reported the file covered. The `RECOMMENDED_TICK_INTERVAL = 512` constant in
# crates/core/src/bus/mod.rs cites one of the ten BY NAME as its licence.
#
# HOW IT CHECKS. It does not parse `cargo test` stdout — the `Running <path>`
# banner goes to stderr and the `0 passed` line to stdout, so pairing them is
# an ordering guess. Instead it asks cargo, in JSON, which test executables the
# invocation builds, then asks each executable TWICE: `--list` for what it
# declares, `--list --ignored` for the subset libtest would skip. The
# difference is what this invocation will actually execute, and that is the
# number the wrapper gates on. A target that declares tests but executes none
# is named by path, before a single test runs.
#
# The harness arguments decide which way the subtraction goes, because they
# decide which half libtest runs:
#
#     (no flag)           executed = declared - ignored
#     -- --ignored        executed = ignored          (the ONLY tests that run)
#     -- --include-ignored executed = declared
#
# so the `-- --ignored` nightly lanes are checked from the other side: a file
# that stops being `#[ignore]`d empties those lanes, and the wrapper says so
# instead of ticking.
#
# Doctests are deliberately out of scope: `cargo test --no-run` does not build
# them, and a crate with no doc examples legitimately reports `0 passed`. That
# trailing zero is also exactly what makes this class easy to MISREAD by eye —
# `cargo test -p labwired-config` really runs 107 tests and then prints a
# fourth `test result: ok. 0 passed` for its (empty) doctest target.
#
# USAGE — drop it in front of an existing CI step, arguments unchanged:
#
#     scripts/ci/cargo-test-nonvacuous.sh -p labwired-core \
#       --features event-scheduler --test board_batch_width -- --nocapture
#
# It compiles once (`--no-run`), verifies, then runs the real `cargo test` with
# the identical arguments and exits with ITS status. The second cargo call is a
# cache hit, so the wrapper costs the `--list` calls and nothing else.
#
# NAME FILTERS. Several former per-file test targets are now modules of one
# grouped binary (`crates/core/tests/<group>/main.rs`), so a lane that used to
# say `--test avr_pwm` now says `--test avr -- avr_pwm::`. The filters (the
# positional harness arguments) are passed to both `--list` calls below, so the
# counts are what the filtered run will execute, and a filter that selects
# nothing in a target is reported as "contains ZERO tests" instead of ticking.
# Because every filter reaches every selected binary, give each grouped binary
# its own invocation (one `cargo test` per group).
#
# Which files are ALLOWED to be all-ignored, and which lane runs them with
# `-- --ignored`, is a separate question answered by name in `NIGHTLY_ONLY` in
# crates/core/src/tests/scheduler_lane_coverage.rs. This script does not decide
# that; it refuses to let either arrangement report a green tick for zero
# executed tests.
# ─────────────────────────────────────────────────────────────────────────────
set -euo pipefail

if [ $# -eq 0 ]; then
    echo "usage: $0 <cargo test arguments...>" >&2
    exit 2
fi

# `--no-run` has to go BEFORE the harness separator, or cargo hands it to
# libtest and the suite runs anyway. Split argv at the first bare `--`.
cargo_args=()
harness_args=()
seen_sep=0
for arg in "$@"; do
    if [ "$seen_sep" -eq 0 ] && [ "$arg" = "--" ]; then
        seen_sep=1
        continue
    fi
    if [ "$seen_sep" -eq 0 ]; then
        cargo_args+=("$arg")
    else
        harness_args+=("$arg")
    fi
done

# Positional harness arguments are name filters; flags (and the values of the
# flags that take one) are not. Passed unchanged to the two `--list` calls.
filters=()
skip_next=0
for arg in ${harness_args[@]+"${harness_args[@]}"}; do
    if [ "$skip_next" -eq 1 ]; then
        skip_next=0
        continue
    fi
    case "$arg" in
        --exact) filters+=("$arg") ;;
        --test-threads|--skip|--format|--color|--logfile|--report-time|--shuffle-seed|-Z)
            skip_next=1 ;;
        -*) ;;
        *) filters+=("$arg") ;;
    esac
done

artifacts="$(mktemp)"
trap 'rm -f "$artifacts"' EXIT

echo "==> cargo test ${cargo_args[*]} --no-run (enumerating test targets)"
if cargo test "${cargo_args[@]}" --no-run --message-format=json >"$artifacts"; then
    :
else
    compile_status=$?
    # Cargo puts rendered compiler errors in JSON stdout for this invocation.
    # Emit the original text before EXIT cleanup; reader failure must not mask
    # Cargo's original status or cause a second compile/test invocation.
    python3 - "$artifacts" <<'PY' >&2 || true
import json, sys

with open(sys.argv[1], encoding="utf-8", errors="replace") as fh:
    for line in fh:
        try:
            msg = json.loads(line)
        except json.JSONDecodeError:
            continue
        if not isinstance(msg, dict) or msg.get("reason") != "compiler-message":
            continue
        message = msg.get("message")
        if not isinstance(message, dict) or message.get("level") not in ("error", "error: internal compiler error"):
            continue
        rendered = message.get("rendered")
        if isinstance(rendered, str):
            sys.stderr.write(rendered)
PY
    exit "$compile_status"
fi

# Pull the test executables out of cargo's JSON. `"test": true` in the profile
# is what marks a compiler-artifact as a libtest binary; it excludes build
# scripts, dependency rlibs and any plain bin target rebuilt along the way.
# `mapfile` is bash 4+, and macOS ships bash 3.2 — read the list the portable
# way so this script behaves the same locally and on the runner.
executables=()
while IFS= read -r line; do
    [ -n "$line" ] && executables+=("$line")
done < <(
    python3 - "$artifacts" <<'PY'
import json, sys

seen = []
with open(sys.argv[1], encoding="utf-8", errors="replace") as fh:
    for line in fh:
        line = line.strip()
        if not line.startswith("{"):
            continue
        try:
            msg = json.loads(line)
        except json.JSONDecodeError:
            continue
        if msg.get("reason") != "compiler-artifact":
            continue
        if not msg.get("profile", {}).get("test"):
            continue
        exe = msg.get("executable")
        if exe and exe not in seen:
            seen.append(exe)
for exe in seen:
    print(exe)
PY
)

# ── ANTI-VACUITY ────────────────────────────────────────────────────────────
# This script's whole job is to catch a suite that checked nothing; a wrapper
# that itself checked nothing would be the same bug one level up. Every
# `cargo test` invocation in this repo builds at least one test binary, so an
# empty list means the JSON shape changed, the arguments selected no target, or
# the compile produced nothing — never "all clear".
if [ ${#executables[@]} -eq 0 ]; then
    {
        echo "FAIL: cargo built NO test executables for: cargo test ${cargo_args[*]}"
        echo "      This wrapper cannot have verified anything. Either the argument"
        echo "      selection matches no target, or the --message-format=json shape"
        echo "      changed. Do not read this as a pass."
    } >&2
    exit 1
fi

# Which half of each binary this invocation will run, decided by the harness
# arguments the caller passed after `--`. `--include-ignored` wins over
# `--ignored` if a lane somehow passes both, matching libtest.
run_mode=default
for arg in ${harness_args[@]+"${harness_args[@]}"}; do
    case "$arg" in
        --include-ignored) run_mode=include-ignored ;;
        --ignored) [ "$run_mode" = include-ignored ] || run_mode=ignored ;;
    esac
done

empty=()          # declares no tests at all
all_skipped=()    # declares tests, executes none of them under this invocation
# One `target|declared|executed|ignored` record per executable, for the roster
# printed below. `bash` 3.2 has no associative arrays either, so this is a plain
# indexed array of pipe-joined fields split at print time — the same reason the
# executable list above is read with a `while read` loop rather than `mapfile`.
roster=()
declared_total=0
ignored_total=0
executed_total=0
for exe in "${executables[@]}"; do
    declared="$("$exe" --list --format terse ${filters[@]+"${filters[@]}"} 2>/dev/null | grep -c ': test$' || true)"
    ignored="$("$exe" --list --ignored --format terse ${filters[@]+"${filters[@]}"} 2>/dev/null | grep -c ': test$' || true)"

    case "$run_mode" in
        ignored)         executed="$ignored" ;;
        include-ignored) executed="$declared" ;;
        *)               executed=$((declared - ignored)) ;;
    esac

    declared_total=$((declared_total + declared))
    ignored_total=$((ignored_total + ignored))
    executed_total=$((executed_total + executed))

    # The binary name is the target name plus cargo's hash suffix; drop the hash
    # so the roster reads as the `--test <name>` a human would type. A unit-test
    # binary for a lib target is named after the crate, which is also what you
    # would pass to `-p`, so both stay greppable.
    roster+=("$(basename "$exe" | sed 's/-[0-9a-f]\{8,\}$//')|$declared|$executed|$ignored")

    if [ "$declared" -eq 0 ]; then
        empty+=("$exe")
    elif [ "$executed" -eq 0 ]; then
        all_skipped+=("$exe  ($declared declared, $ignored ignored)")
    fi
done

echo "==> ${#executables[@]} test target(s): $declared_total declared, \
$executed_total executed by this invocation ($ignored_total ignored, run mode: $run_mode)"

# ── THE SKIP ROSTER ─────────────────────────────────────────────────────────
# The counts above were already in hand and were thrown away: the script only
# ever spoke up to FAIL. That left the interesting middle case silent — a target
# that executes SOME of its tests and skips the rest passes this gate and prints
# nothing, so "42 declared, 3 executed, 39 ignored" and "3 declared, 3 executed"
# were the same green tick. `esp32c3_walk_differential` sat at 11 declared / 1
# executed inside a merge-gating lane and it took a person reading the file to
# notice.
#
# Printing it costs nothing — no extra `--list` call, no extra compile — and it
# turns the per-lane skip surface into something a reviewer can see on the run
# page instead of something they have to reconstruct from the source tree.
#
# `$GITHUB_STEP_SUMMARY` is a file path Actions gives every step; anything
# appended to it renders as Markdown on the job page. Outside Actions the
# variable is unset and the same table goes to stdout, so a local invocation
# shows the same numbers CI will.
emit_roster() {
    printf '\n### `cargo test %s` — %s test target(s), run mode `%s`\n\n' \
        "${cargo_args[*]}" "${#executables[@]}" "$run_mode"
    printf '| target | declared | executed | ignored | mode |\n'
    printf '| --- | ---: | ---: | ---: | --- |\n'
    for row in ${roster[@]+"${roster[@]}"}; do
        # bash 3.2: split the record with IFS rather than a `read -a`/`mapfile`.
        old_ifs="$IFS"
        IFS='|'
        # shellcheck disable=SC2086  # the word split on IFS='|' IS the parse
        set -- $row
        IFS="$old_ifs"
        printf '| `%s` | %s | %s | %s | %s |\n' "$1" "$2" "$3" "$4" "$run_mode"
    done
    printf '| **total** | **%s** | **%s** | **%s** | %s |\n' \
        "$declared_total" "$executed_total" "$ignored_total" "$run_mode"
    printf '\n'
}

if [ -n "${GITHUB_STEP_SUMMARY:-}" ]; then
    emit_roster >>"$GITHUB_STEP_SUMMARY"
else
    emit_roster
fi

if [ ${#empty[@]} -gt 0 ]; then
    {
        echo
        echo "FAIL: ${#empty[@]} test target(s) contain ZERO tests:"
        printf '        %s\n' "${empty[@]}"
        echo
        echo "  A libtest binary with no tests prints \`test result: ok. 0 passed\`"
        echo "  and exits 0, so this step would have reported GREEN while checking"
        echo "  nothing. Almost always the file is behind \`#![cfg(feature = ...)]\`"
        echo "  and this invocation did not pass the feature."
        echo
        echo "  Fix it in the manifest, not here: give the target a"
        echo "    [[test]]"
        echo "    name = \"<target>\""
        echo "    required-features = [\"<feature>\"]"
        echo "  block, and cargo will REFUSE to build it without the feature"
        echo "  instead of reporting it green. That contract is enforced by"
        echo "  crates/core/src/tests/no_vacuous_test_targets.rs."
    } >&2
    exit 1
fi

if [ ${#all_skipped[@]} -gt 0 ]; then
    {
        echo
        echo "FAIL: ${#all_skipped[@]} test target(s) declare tests but EXECUTE NONE"
        echo "      under this invocation (run mode: $run_mode):"
        printf '        %s\n' "${all_skipped[@]}"
        echo
        if [ "$run_mode" = ignored ]; then
            echo "  This lane passes \`-- --ignored\`, so it runs the ignored tests and"
            echo "  NOTHING else. A target with no \`#[ignore]\`d tests left contributes"
            echo "  \`0 passed\` to it — the ignore was probably removed, and the test now"
            echo "  belongs in a default lane. Move it, or drop it from this step."
        else
            echo "  Every test in these targets is \`#[ignore]\`d, so libtest prints"
            echo "  \`test result: ok. 0 passed; 0 failed; N ignored\` and exits 0. The"
            echo "  step reports GREEN having run nothing — the same failure as an empty"
            echo "  binary, one word apart in the log."
            echo
            echo "  Either run them where they can execute:"
            echo "    cargo test --release <args> -- --ignored"
            echo "  (see the \`-- --ignored\` steps in .github/workflows/core-nightly.yml),"
            echo "  or stop naming the target in a lane that cannot run it. Whether a"
            echo "  file is allowed to be nightly-only is decided by name in NIGHTLY_ONLY"
            echo "  in crates/core/src/tests/scheduler_lane_coverage.rs."
        fi
    } >&2
    exit 1
fi

echo "==> cargo test ${cargo_args[*]}${harness_args[*]:+ -- ${harness_args[*]}}"
if [ ${#harness_args[@]} -gt 0 ]; then
    exec cargo test "${cargo_args[@]}" -- "${harness_args[@]}"
else
    exec cargo test "${cargo_args[@]}"
fi
