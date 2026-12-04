"""The nightly onboarding matrix must build what the Renode inventory measures.

`scripts/run_renode_onboarding_inventory.py` (SMOKE_MAPPINGS) produces the
committed Renode scoreboard. `.github/workflows/core-onboarding-smoke.yml`
reruns the same targets every night. When the two disagree on the crate,
target triple or feature set, the nightly cell builds a different binary than
the one the smoke script loads, and fails while the scoreboard says `pass`
(21 Renode cells failed this way on main in November 2026).
"""

from __future__ import annotations

import importlib.util
from pathlib import Path

import yaml

ROOT = Path(__file__).resolve().parents[2]
WORKFLOW = ROOT / ".github" / "workflows" / "core-onboarding-smoke.yml"
INVENTORY = ROOT / "scripts" / "run_renode_onboarding_inventory.py"
BUILD_KEYS = ("prebuilt_firmware", "crate", "target", "features", "target_features", "cli_features", "cli_profile")


def inventory_mappings() -> dict:
    spec = importlib.util.spec_from_file_location("renode_inventory", INVENTORY)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module.SMOKE_MAPPINGS


def workflow_cells() -> dict:
    workflow = yaml.safe_load(WORKFLOW.read_text(encoding="utf-8"))
    cells = {}
    for job in workflow["jobs"].values():
        matrix = (job.get("strategy") or {}).get("matrix") or {}
        for cell in matrix.get("include") or []:
            cells[cell["id"]] = cell
    return cells


def test_every_inventory_target_has_a_nightly_cell():
    missing = sorted(set(inventory_mappings()) - set(workflow_cells()))
    assert missing == []


def test_nightly_cells_build_the_inventory_firmware():
    cells = workflow_cells()
    drift = []
    for target_id, mapping in sorted(inventory_mappings().items()):
        cell = cells.get(target_id)
        if cell is None or "firmware_build_script" in cell:
            continue
        for key in BUILD_KEYS:
            want = mapping.get(key) or None
            have = cell.get(key) or None
            if want != have:
                drift.append(f"{target_id}.{key}: inventory={want!r} workflow={have!r}")
    assert drift == []


def test_nightly_cells_run_the_inventory_script():
    cells = workflow_cells()
    drift = [
        f"{target_id}: inventory={mapping['script']!r} workflow={cells[target_id].get('script')!r}"
        for target_id, mapping in sorted(inventory_mappings().items())
        if target_id in cells and mapping.get("script") and cells[target_id].get("script") != mapping["script"]
    ]
    assert drift == []
