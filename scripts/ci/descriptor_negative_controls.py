#!/usr/bin/env python3
# LabWired - Firmware Simulation Platform
# SPDX-License-Identifier: MIT
"""Failing negative controls for a real-ELF smoke on a shipped chip descriptor.

A controls file (JSON, so this needs no third-party module) names a shipped
descriptor, a smoke script that already passes on it, and a list of one-field
mutations. For each mutation this copies the SHIPPED descriptor, applies the
exact-text replacement, and runs the same ELF with the same assertions. A
control holds only if `labwired test` exits 1 (assertion failure, not a config
or runtime error) and an assertion containing `must_fail` is among the failed
ones. An unmutated copy must exit 0 first, so a broken harness cannot make
every control "fail" for the wrong reason.

The copies are generated from the shipped file at run time, so they cannot
drift from it.

    python3 scripts/ci/descriptor_negative_controls.py \\
        --cli target/debug/labwired \\
        --controls examples/efr32mg24/ci/negative-controls.json \\
        --out out/negative-controls/efr32mg24
"""

from __future__ import annotations

import argparse
import json
import re
import shutil
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
EXIT_PASS = 0
EXIT_ASSERT_FAIL = 1
FIRMWARE_RE = re.compile(r'^(\s*firmware:\s*)"([^"]+)"\s*$', re.MULTILINE)
SYSTEM_RE = re.compile(r'^(\s*system:\s*)"([^"]+)"\s*$', re.MULTILINE)


def build_case(spec: dict, case_dir: Path, replace: list[str] | None) -> Path:
    chip = (ROOT / spec["chip"]).read_text()
    if replace:
        old, new = replace
        if chip.count(old) != 1:
            raise SystemExit(f"{spec['chip']}: text not found exactly once: {old!r}")
        chip = chip.replace(old, new)

    script_path = ROOT / spec["script"]
    script = script_path.read_text()
    firmware = FIRMWARE_RE.findall(script)
    systems = SYSTEM_RE.findall(script)
    if len(firmware) != 1 or len(systems) != 1:
        raise SystemExit(f"{spec['script']}: expected one firmware and one system input")
    elf = (script_path.parent / firmware[0][1]).resolve()
    if not elf.is_file():
        raise SystemExit(f"missing firmware ELF {elf}")
    script = FIRMWARE_RE.sub(lambda m: f'{m.group(1)}"{elf}"', script)
    script = SYSTEM_RE.sub(lambda m: f'{m.group(1)}"./system.yaml"', script)

    case_dir.mkdir(parents=True, exist_ok=True)
    (case_dir / "chip.yaml").write_text(chip)
    (case_dir / "system.yaml").write_text('name: "negative-control"\nchip: "./chip.yaml"\n')
    (case_dir / "script.yaml").write_text(script)
    return case_dir / "script.yaml"


def run(cli: str, script: Path, case_dir: Path) -> int:
    # Never accept a previous invocation's assertions when this invocation
    # exits before producing a result (for example, on a configuration error).
    output_dir = case_dir / "run"
    if output_dir.exists():
        shutil.rmtree(output_dir)
    with open(case_dir / "cli.log", "w") as log:
        return subprocess.run(
            [cli, "test", "--script", str(script), "--output-dir", str(output_dir),
             "--no-uart-stdout"],
            stdout=log, stderr=subprocess.STDOUT, check=False,
        ).returncode


def failed_assertions(case_dir: Path) -> list[str]:
    result = json.loads((case_dir / "run/result.json").read_text())
    return [json.dumps(a.get("assertion")) for a in result.get("assertions", []) if not a.get("passed")]


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--cli", required=True)
    ap.add_argument("--controls", required=True, type=Path)
    ap.add_argument("--out", required=True, type=Path)
    args = ap.parse_args()

    spec = json.loads(args.controls.read_text())
    problems: list[str] = []

    baseline = args.out / "baseline"
    rc = run(args.cli, build_case(spec, baseline, None), baseline)
    if rc != EXIT_PASS:
        problems.append(f"baseline copy of {spec['chip']} exited {rc}, expected 0 ({baseline}/cli.log)")
    else:
        print(f"ok: baseline copy of {spec['chip']} exits 0")

    for control in spec["controls"]:
        name, must_fail = control["name"], control["must_fail"]
        case_dir = args.out / name
        rc = run(args.cli, build_case(spec, case_dir, control["replace"]), case_dir)
        if rc != EXIT_ASSERT_FAIL:
            problems.append(f"{name}: exited {rc}, expected 1 = assertion failure ({case_dir}/cli.log)")
            continue
        try:
            failed = failed_assertions(case_dir)
        except (OSError, ValueError, TypeError) as error:
            problems.append(f"{name}: missing or invalid result.json: {error}")
            continue
        if not any(must_fail in a for a in failed):
            problems.append(f"{name}: no failed assertion contains {must_fail!r}; failed: {failed}")
            continue
        print(f"ok: {name} exits 1 and fails {must_fail!r}")

    for problem in problems:
        print(f"::error::{problem}")
    return 1 if problems else 0


if __name__ == "__main__":
    sys.exit(main())
