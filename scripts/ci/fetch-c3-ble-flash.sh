#!/usr/bin/env bash
# Build and compose the ESP32-C3 Arduino BLE fixtures. The hosted compiler
# cache expired two app blobs after 90 days. Rebuild the four real sketches
# instead, and verify both the parts and the final flash against the pins.
#
# A caller with a persistent, content-addressed mirror can still set
# C3_BLE_BLOB_BASE_URL to fetch its parts without installing PlatformIO.
#
# Usage: scripts/ci/fetch-c3-ble-flash.sh [dest-dir] [manifest]
#        default dest:     fixtures/esp32c3-ble/  (.gitignore covers it)
#        default manifest: scripts/ci/c3-ble-flash.sha256
#
# The manifest argument is what lets ONE fetch/compose/verify mechanism serve
# every C3 BLE gate instead of a copy per image. The second manifest in-tree is
# `c3-ble-node-flash.sha256` (the two-way advertise+scan node image the
# `e2e_esp32c3_ble_two_node` gate boots as BOTH nodes):
#
#   scripts/ci/fetch-c3-ble-flash.sh fixtures/esp32c3-ble \
#       scripts/ci/c3-ble-node-flash.sha256
#
# Env:   C3_BLE_BLOB_BASE_URL  optional mirror with files named by SHA-256
set -euo pipefail

dest="${1:-fixtures/esp32c3-ble}"
base="${C3_BLE_BLOB_BASE_URL:-https://api.labwired.com/v1/blobs/sha256}"
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
sums="${2:-$here/c3-ble-flash.sha256}"

[ -f "$sums" ] || { echo "missing checksum manifest: $sums" >&2; exit 1; }

# GNU coreutils on CI, BSD/macOS locally. Same digest either way.
if command -v sha256sum >/dev/null 2>&1; then
  _sha256() { sha256sum "$1" | cut -d' ' -f1; }
elif command -v shasum >/dev/null 2>&1; then
  _sha256() { shasum -a 256 "$1" | cut -d' ' -f1; }
else
  echo "no sha256sum or shasum on PATH — cannot verify digests, refusing to run" >&2
  exit 1
fi

mkdir -p "$dest"
# Bucket the part cache by manifest: two manifests share part NAMES (`app`) with
# different digests, so one shared directory would make them evict each other on
# every alternating run. The digest check would still catch it — this only
# avoids the pointless re-download.
parts_dir="$dest/parts/$(basename "$sums" .sha256)"
mkdir -p "$parts_dir"

# Build one sketch at a time in the ignored destination so PlatformIO can
# reuse the Arduino core across all four. Stock GATT examples come directly
# from the pinned framework. Keep its packages outside the project tree.
build_parts() {
  local project="$dest/project" sketch="$1"
  if ! command -v pio >/dev/null 2>&1; then
    python3 -m venv "$dest/venv"
    "$dest/venv/bin/python" -m pip install --quiet platformio==6.2.0
    export PATH="$(cd "$dest/venv/bin" && pwd):$PATH"
  fi
  export PLATFORMIO_CORE_DIR="${PLATFORMIO_CORE_DIR:-$(cd "$dest" && pwd)/platformio}"
  export SOURCE_DATE_EPOCH=1700000000
  mkdir -p "$project/src"
  cp "$here/c3-ble/platformio.ini" "$project/"
  local framework="$PLATFORMIO_CORE_DIR/packages/framework-arduinoespressif32"
  case "$sketch" in
    probe|node) cp "$here/c3-ble/$sketch.cpp" "$project/src/main.cpp" ;;
    client|notify)
      pio pkg install -d "$project"
      {
        echo '#include <Arduino.h>'
        cat "$framework/libraries/BLE/examples/BLE_$sketch/BLE_$sketch.ino"
      } > "$project/src/main.cpp"
      ;;
  esac
  pio run -j 3 -d "$project"
  local built="$project/.pio/build/esp32c3"
  cp "$built/bootloader.bin" "$parts_dir/bootloader.bin"
  cp "$built/partitions.bin" "$parts_dir/partition-table.bin"
  cp "$framework/tools/partitions/boot_app0.bin" "$parts_dir/otadata.bin"
  cp "$built/firmware.bin" "$parts_dir/app.bin"
}

sketch=""
if [[ -z "${C3_BLE_BLOB_BASE_URL:-}" ]]; then
  case "$(basename "$sums")" in
    c3-ble-flash.sha256) sketch=probe ;;
    c3-ble-node-flash.sha256) sketch=node ;;
    c3-ble-gatt-notify-flash.sha256) sketch=notify ;;
    c3-ble-gatt-client-flash.sha256) sketch=client ;;
  esac
fi
if [[ -n "$sketch" ]]; then
  build_parts "$sketch" >&2
fi

image_sha=""
image_name=""
offsets=()
names=()

while read -r want off name; do
  case "$want" in ''|\#*) continue ;; esac
  if [ "$off" = "image" ]; then
    image_sha="$want"
    image_name="$name"
    continue
  fi

  out="$parts_dir/$name.bin"
  if [[ -n "$sketch" ]]; then
    got="$(_sha256 "$out")"
    if [[ "$got" != "$want" ]]; then
      echo "BUILD DIGEST MISMATCH  $name: expected $want, got $got" >&2
      exit 1
    fi
    echo "ok (built)    $name"
  elif [ -f "$out" ] && [ "$(_sha256 "$out")" = "$want" ]; then
    echo "ok (cached)   $name"
  else
    if ! curl -fsSL --retry 3 --retry-connrefused -o "$out.tmp" "$base/$want"; then
      echo "FETCH FAILED  $name  ($base/$want)" >&2
      rm -f "$out.tmp"
      exit 1
    fi
    got="$(_sha256 "$out.tmp")"
    if [ "$got" != "$want" ]; then
      # The blob store is content-addressed, so this should be impossible.
      # If it ever happens, something is serving the wrong bytes under the
      # right name and the gate must NOT boot them.
      echo "DIGEST MISMATCH  $name" >&2
      echo "  expected $want" >&2
      echo "  got      $got" >&2
      rm -f "$out.tmp"
      exit 1
    fi
    mv "$out.tmp" "$out"
    echo "ok (fetched)  $name"
  fi
  offsets+=("$off")
  names+=("$out")
done < "$sums"

[ -n "$image_sha" ] || { echo "manifest has no 'image' row: $sums" >&2; exit 1; }

image="$dest/$image_name"
if [ -f "$image" ] && [ "$(_sha256 "$image")" = "$image_sha" ]; then
  echo "ok (cached)   $image_name"
  echo "$image"
  exit 0
fi

# Compose: 4 MiB of erased flash (0xFF), parts written at their offsets. `dd`
# with a 0xFF-filled base is the portable way to do this with no Python
# dependency in the job.
tmp="$image.tmp"
rm -f "$tmp"
# 4 MiB of 0xFF. tr from /dev/zero is portable; `head -c` bounds it exactly.
head -c 4194304 /dev/zero | LC_ALL=C tr '\000' '\377' > "$tmp"
for i in "${!names[@]}"; do
  off=$(( ${offsets[$i]} ))
  # Seek in 4 KiB blocks, not bytes: `dd bs=1` on the ~1 MB app part is a
  # million single-byte writes. Every flash offset here is 4 KiB-aligned
  # (that is a property of esptool layouts, not luck) — assert it rather
  # than assume it, because a misaligned seek would silently place the part
  # at the wrong address and the composed-image digest check below would
  # then be the only thing between us and a mystery.
  if [ $(( off % 4096 )) -ne 0 ]; then
    echo "offset ${offsets[$i]} is not 4 KiB-aligned" >&2
    rm -f "$tmp"
    exit 1
  fi
  dd if="${names[$i]}" of="$tmp" bs=4096 seek=$(( off / 4096 )) conv=notrunc status=none
done

got="$(_sha256 "$tmp")"
if [ "$got" != "$image_sha" ]; then
  echo "COMPOSED IMAGE DIGEST MISMATCH  $image_name" >&2
  echo "  expected $image_sha" >&2
  echo "  got      $got" >&2
  echo "  Every part verified, so the composition (offsets / pad byte / size)" >&2
  echo "  is what changed. Fix it here, do not repin." >&2
  rm -f "$tmp"
  exit 1
fi
mv "$tmp" "$image"
echo "ok (composed) $image_name"
echo "$image"
