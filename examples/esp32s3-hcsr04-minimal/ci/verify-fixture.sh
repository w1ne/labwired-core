#!/usr/bin/env bash
set -euo pipefail

repo_root="$(git rev-parse --show-toplevel)"

python3 - "${repo_root}" <<'PY'
import hashlib
import json
import sys
from pathlib import Path

repo = Path(sys.argv[1])
fixture_dir = repo / "tests/fixtures/esp32s3-hcsr04-minimal"
manifest = json.loads((fixture_dir / "MANIFEST.json").read_text(encoding="utf-8"))
for name, artifact in (
    ("firmware.elf", fixture_dir / "firmware.elf"),
    ("partitions.bin", fixture_dir / "partitions.bin"),
    ("esp32s3_drom.bin", repo / "crates/core/roms/esp32s3/esp32s3_drom.bin"),
):
    if not artifact.is_file():
        raise SystemExit(f"missing committed fixture artifact: {artifact}")
    expected = manifest.get(name, {}).get("sha256")
    actual = hashlib.sha256(artifact.read_bytes()).hexdigest()
    if actual != expected:
        raise SystemExit(f"{name} digest mismatch: {actual} != {expected}")
    print(f"{name} digest verified: {actual}")
for name in (
    "examples/esp32s3-hcsr04-minimal/firmware/src/main.cpp",
    "examples/esp32s3-hcsr04-minimal/firmware/platformio.ini",
    "examples/esp32s3-hcsr04-minimal/firmware/reproducible.py",
):
    expected = manifest["source_sha256"][name]
    actual = hashlib.sha256((repo / name).read_bytes()).hexdigest()
    if actual != expected:
        raise SystemExit(f"{name} digest mismatch: {actual} != {expected}")
    print(f"{name} digest verified: {actual}")
PY
