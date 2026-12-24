#!/usr/bin/env python3
"""Run the Renode onboarding smokes whose firmware is built from a crate.

example_smokes.sh runs a smoke only when its ELF is on disk, so it reports these
rows as UNCOVERED. This builds each firmware and runs its script. Rows that share
a crate and target write the same ELF, so they go in separate waves: a wave
builds its firmware, then runs its smokes in parallel. It does not write the
committed scoreboard metrics.

Usage: LABWIRED_BIN=path/to/labwired renode_parity_built_rows.py [TARGET_ID...]
"""

from __future__ import annotations

import os
import subprocess
import sys
import tempfile
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(REPO_ROOT / "scripts"))

from run_renode_onboarding_inventory import SMOKE_MAPPINGS  # noqa: E402


def run(command: list[str], env: dict[str, str]) -> tuple[bool, str]:
    result = subprocess.run(
        command, cwd=REPO_ROOT, env=env, text=True, errors="replace",
        stdout=subprocess.PIPE, stderr=subprocess.STDOUT, check=False,
    )
    return result.returncode == 0, result.stdout


def build(row: dict[str, str]) -> tuple[bool, str]:
    command = ["cargo", "build", "--locked", "--release", "-p", row["crate"], "--target", row["target"]]
    if row.get("features"):
        command += ["--features", row["features"]]
    env = dict(os.environ)
    if row.get("target_features"):
        flags = "-C target-feature=+" + row["target_features"].replace(",", ",+")
        env["RUSTFLAGS"] = f"{env.get('RUSTFLAGS', '')} {flags}".strip()
    return run(command, env)


def smoke(cli: str, row: dict[str, str], out_dir: Path) -> tuple[bool, str]:
    return run(
        [cli, "test", "--script", row["script"], "--output-dir", str(out_dir), "--no-uart-stdout"],
        dict(os.environ),
    )


def waves(rows: dict[str, dict[str, str]]) -> list[list[str]]:
    """Split rows so that no wave holds two rows that write the same ELF."""
    result: list[list[str]] = []
    used: dict[tuple[str, str], int] = {}
    for target, row in rows.items():
        key = (row["crate"], row["target"])
        index = used.get(key, 0)
        used[key] = index + 1
        if index == len(result):
            result.append([])
        result[index].append(target)
    return result


def main() -> int:
    cli = os.environ.get("LABWIRED_BIN")
    if not cli:
        raise SystemExit("set LABWIRED_BIN to the labwired binary")
    crate_rows = {target: row for target, row in sorted(SMOKE_MAPPINGS.items()) if row.get("crate")}
    unknown = [target for target in sys.argv[1:] if target not in crate_rows]
    if unknown:
        raise SystemExit(f"not a crate-built onboarding row: {', '.join(unknown)}")
    rows = {t: row for t, row in crate_rows.items() if not sys.argv[1:] or t in sys.argv[1:]}

    failed = []

    def report(target: str, stage: str, ok: bool, log: str) -> None:
        print(f"{'PASS' if ok else 'FAIL'} {target}" + ("" if ok else f" ({stage})"), flush=True)
        if not ok:
            failed.append(target)
            print("\n".join(log.splitlines()[-25:]), file=sys.stderr, flush=True)

    with tempfile.TemporaryDirectory() as tmp, ThreadPoolExecutor(os.cpu_count()) as pool:
        for wave in waves(rows):
            built = []
            for target in wave:
                ok, log = build(rows[target])
                if ok:
                    built.append(target)
                else:
                    report(target, "build", ok, log)
            results = pool.map(lambda t: smoke(cli, rows[t], Path(tmp) / t), built)
            for target, (ok, log) in zip(built, results):
                report(target, "smoke", ok, log)
    print(f"Renode parity, crate-built rows: {len(rows) - len(failed)}/{len(rows)} passed")
    if failed:
        print(f"FAILED: {' '.join(sorted(failed))}")
    return 1 if failed else 0


if __name__ == "__main__":
    raise SystemExit(main())
