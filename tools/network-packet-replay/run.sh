#!/usr/bin/env bash
set -euo pipefail
replay_dir=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
replay_root=$(cd -- "$replay_dir/../.." && pwd)
replay_build="$replay_dir/.build"
replay_deps=${REPLAY_DEPS_DIR:-"$replay_root/target/debug/deps"}
mkdir -p "$replay_build"
export LABWIRED_REPLAY_FAST_HASHER="$replay_build/fast_hasher.rs"
export LABWIRED_REPLAY_CORE_REVISION
export LABWIRED_REPLAY_AIR_SHA256
export LABWIRED_REPLAY_SCHEDULER_SHA256
export LABWIRED_REPLAY_DRIVER_SHA256
LABWIRED_REPLAY_CORE_REVISION=$(git -C "$replay_root" rev-parse HEAD)
LABWIRED_REPLAY_AIR_SHA256=$(sha256sum "$replay_root/crates/core/src/peripherals/ieee802154_air.rs" | cut -d' ' -f1)
LABWIRED_REPLAY_SCHEDULER_SHA256=$(sha256sum "$replay_root/crates/core/src/sched/event_scheduler.rs" | cut -d' ' -f1)
# One hash over every driver module, concatenated in sorted file-name order.
replay_sources=$(cd "$replay_dir" && LC_ALL=C ls -- *.rs)
LABWIRED_REPLAY_DRIVER_SHA256=$(cd "$replay_dir" && cat -- $replay_sources | sha256sum | cut -d' ' -f1)
python3 - "$replay_root" "$replay_build" "$replay_deps" <<'PY'
import json, pathlib, sys
root, build, deps = map(pathlib.Path, sys.argv[1:])
source = (root / 'crates/core/src/lib.rs').read_text()
start = source.index('#[derive(Default, Clone, Copy)]\npub struct FastHasher')
end = source.index('/// Drop-in replacement for `HashMap`', start)
(build / 'fast_hasher.rs').write_text(source[start:end])
paths = {}
for name in ['serde', 'serde_json', 'libm']:
    found = sorted(deps.glob('lib' + name + '-*.rlib'), key=lambda p:p.stat().st_mtime, reverse=True)
    if not found:
        raise SystemExit('Missing ' + name + ' dependency. Set REPLAY_DEPS_DIR to a compatible Cargo deps directory; see README.')
    paths[name] = str(found[0])
(build / 'dependency-paths.json').write_text(json.dumps(paths))
PY
replay_serde=$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["serde"])' "$replay_build/dependency-paths.json")
replay_json=$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["serde_json"])' "$replay_build/dependency-paths.json")
replay_libm=$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["libm"])' "$replay_build/dependency-paths.json")
rustc --edition 2021 -C opt-level=3 -C debuginfo=0 -C panic=abort -A dead_code \
  -L "dependency=$replay_deps" --extern "serde=$replay_serde" --extern "serde_json=$replay_json" --extern "libm=$replay_libm" \
  "$replay_dir/replay.rs" -o "$replay_build/packet-replay"
python3 - "$replay_root" "$replay_build" <<'PY'
import datetime, hashlib, json, os, pathlib, subprocess, sys
root, build = map(pathlib.Path, sys.argv[1:])
def sha(path): return hashlib.sha256(path.read_bytes()).hexdigest()
files = ['crates/core/src/peripherals/ieee802154_air.rs','crates/core/src/sched/event_scheduler.rs',
         'crates/core/src/lib.rs','tools/network-packet-replay/run.sh']
files += sorted(str(p.relative_to(root)) for p in (root / 'tools/network-packet-replay').glob('*.rs'))
manifest = {'schema_version':1, 'core_revision':os.environ['LABWIRED_REPLAY_CORE_REVISION'],
    'built_at_utc':datetime.datetime.now(datetime.timezone.utc).isoformat(),
    'rustc_version':subprocess.check_output(['rustc','--version'],text=True).strip(),
    'binary_path':str(build / 'packet-replay'), 'binary_sha256':sha(build / 'packet-replay'),
    'source_sha256':{f:sha(root / f) for f in files},
    'extracted_fast_hasher_sha256':sha(build / 'fast_hasher.rs'),
    'build_profile':'rustc opt-level=3 panic=abort; production medium and scheduler modules; no native firmware'}
(build / 'provenance.json').write_text(json.dumps(manifest,indent=2)+'\n')
PY
if [[ ${1:-} == --build-only ]]; then
  printf '%s\n' "$replay_build/packet-replay"
else
  exec "$replay_build/packet-replay" "$@"
fi
