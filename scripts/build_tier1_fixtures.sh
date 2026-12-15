#!/usr/bin/env bash
# Rebuild the committed Tier-1 fixture blobs from source and refresh MANIFEST.json.
# Needs the espressif Rust toolchain (`source ~/export-esp.sh`) + espflash.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
OUT="$ROOT/tests/fixtures/tier1"
mkdir -p "$OUT"
cd "$ROOT"

# Preserve users' local link flags. Remap host-specific paths in DWARF and
# panic locations without replacing target-specific rustflags in .cargo/.
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
cp "$OUT/MANIFEST.json" "$tmp/previous.json"
# Use a stable ESP-IDF bootloader timestamp.
export SOURCE_DATE_EPOCH=0
export TIER1_ROOT="$ROOT"
cat > "$tmp/rustc" <<'WRAPPER'
#!/usr/bin/env bash
exec "$@" --remap-path-prefix="$TIER1_ROOT=/labwired" \
  --remap-path-prefix="${CARGO_HOME:-$HOME/.cargo}=/cargo" \
  --remap-path-prefix="${RUSTUP_HOME:-$HOME/.rustup}=/rustup"
WRAPPER
chmod +x "$tmp/rustc"
export RUSTC_WRAPPER="$tmp/rustc"

build_s3() {
  local src="$ROOT/examples/tier1-fixture/esp32s3"
  (cd "$src" && cargo build --locked --release)
  local elf="$src/target/xtensa-esp32s3-none-elf/release/tier1-fixture-esp32s3"
  cp "$elf" "$OUT/esp32s3.elf"
  espflash save-image --chip esp32s3 --merge "$elf" "$OUT/esp32s3-flash.bin"
}

build_s3

# Per-family fixture builders (added with the full-matrix expansion).
for fam in scripts/tier1/build_*.sh; do
  [ -x "$fam" ] || chmod +x "$fam"
  "$ROOT/$fam"
done

(cd "$OUT" && python3 - "$tmp/previous.json" <<'EOF'
import hashlib, json, pathlib, subprocess, sys
previous = json.loads(pathlib.Path(sys.argv[1]).read_text())
rev = subprocess.run(["git", "rev-parse", "HEAD"], capture_output=True, text=True).stdout.strip()
manifest = {}
for f in sorted(pathlib.Path(".").iterdir()):
    if f.suffix in (".elf", ".bin"):
        digest = hashlib.sha256(f.read_bytes()).hexdigest()
        old = previous.get(f.name, {})
        manifest[f.name] = old if old.get("sha256") == digest else {
            "sha256": digest,
            "source_rev": rev,
        }
pathlib.Path("MANIFEST.json").write_text(json.dumps(manifest, indent=2) + "\n")
print("MANIFEST.json refreshed")
EOF
)
