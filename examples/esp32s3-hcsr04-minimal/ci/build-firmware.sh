#!/usr/bin/env bash
set -euo pipefail

repo_root="$(git rev-parse --show-toplevel)"
project_dir="${repo_root}/examples/esp32s3-hcsr04-minimal/firmware"
fixture_dir="${1:-${repo_root}/tests/fixtures/esp32s3-hcsr04-minimal}"
elf="${fixture_dir}/firmware.elf"
partitions="${fixture_dir}/partitions.bin"
manifest="${fixture_dir}/MANIFEST.json"
build_dir="${project_dir}/.pio/build/esp32s3_hcsr04_minimal"

export SOURCE_DATE_EPOCH=0
pio run --project-dir "${project_dir}" --environment esp32s3_hcsr04_minimal --target clean
pio run --project-dir "${project_dir}" --environment esp32s3_hcsr04_minimal
mkdir -p "${fixture_dir}"
cp "${build_dir}/firmware.elf" "${elf}"
cp "${build_dir}/partitions.bin" "${partitions}"

python3 - "${repo_root}" "${elf}" "${partitions}" "${manifest}" <<'PY'
import hashlib
import json
import sys
from pathlib import Path

repo, elf, partitions, manifest = map(Path, sys.argv[1:])
entries = {
    path.name: {
        "sha256": hashlib.sha256(path.read_bytes()).hexdigest(),
    }
    for path in (elf, partitions)
}
entries["esp32s3_drom.bin"] = {
    "sha256": hashlib.sha256((repo / "crates/core/roms/esp32s3/esp32s3_drom.bin").read_bytes()).hexdigest()
}
entries["source_sha256"] = {
    str(path.relative_to(repo)): hashlib.sha256(path.read_bytes()).hexdigest()
    for path in (
        repo / "examples/esp32s3-hcsr04-minimal/firmware/src/main.cpp",
        repo / "examples/esp32s3-hcsr04-minimal/firmware/platformio.ini",
        repo / "examples/esp32s3-hcsr04-minimal/firmware/reproducible.py",
    )
}
manifest.write_text(json.dumps(entries, indent=2) + "\n", encoding="utf-8")
print(f"recorded firmware and partition-table checksums in {manifest}")
PY
