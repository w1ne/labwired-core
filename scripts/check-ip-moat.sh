#!/usr/bin/env bash
# [V3-IP-MOAT] Flex/device models live in private w1ne/labwired-ip.
#
# Public labwired-core may keep, fix, migrate or delete the device YAML models
# and calibrated analog/SPICE fixtures it already has, but must not gain new
# ones. Fails when a file under the guarded trees is missing from
# scripts/ip-moat-inventory.txt, and when the inventory names a file that is
# gone. A single generic starter contact may replace the existing Rust kit.
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
inventory="scripts/ip-moat-inventory.txt"
cd "$root"

list_guarded() {
    { find configs/devices -type f \( -name '*.yaml' -o -name '*.yml' \) 2>/dev/null
      find crates/core/tests/fixtures/analog_ngspice -type f 2>/dev/null
    } | LC_ALL=C sort
}

# --base REF (PR lanes): the list may only shrink relative to the PR base, so
# a PR cannot whitelist its own new file by appending it here.
check_shrinks_vs_base() {
    local base="$1" list="$2" tag="$3" bad=0
    git rev-parse --verify --quiet "$base^{commit}" >/dev/null \
        || { echo "$tag: --base ref '$base' not found (fetch-depth 0?)" >&2; exit 1; }
    git cat-file -e "$base:$list" 2>/dev/null || return 0   # bootstrap PR
    local legacy="crates/core/src/peripherals/components/button.rs"
    # The starter admission pins the reviewed blob of this one descriptor, and
    # it is bound to its cutover (`$legacy` present in the base, gone in the PR),
    # so an already-admitted starter cannot be reused to smuggle in a second
    # YAML later. Changing the pin without a new admission showing up in the
    # diff is a review stop, not a maintenance edit - which is also why
    # scripts/ci/test-ip-moat.sh checks it against the admitted history, not the
    # working tree.
    local approved_starter="34a308e288758fcf41de0e3c71376861b750c881"
    declare -A base_set=()
    while IFS= read -r l; do base_set["$l"]=1; done < <(git show "$base:$list" | sed -e 's/#.*//' -e 's/^[[:space:]]*//' -e 's/[[:space:]]*$//' | grep -v '^$' || true)
    while IFS= read -r l; do
        if [[ -z "${base_set[$l]:-}" ]]; then
            # The public starter is a format migration of the existing passive
            # contact behavior. Admit only the reviewed blob with the Rust deletion.
            if [[ "$l" == configs/devices/pushbutton.yaml && -f "$l" && ! -e "$legacy" && ! -L "$legacy" ]] \
                && git cat-file -e "$base:$legacy" 2>/dev/null; then
                if [[ "$(git hash-object --no-filters -- "$l")" == "$approved_starter" ]]; then
                    echo "$tag: accepted passive starter descriptor replacing the legacy Rust kit."
                else
                    echo "$tag: '$l' does not match the approved starter blob." >&2
                    bad=1
                fi
                continue
            fi
            echo "$tag: '$l' was added to $list; the list may only shrink." >&2
            bad=1
        fi
    done < <(sed -e 's/#.*//' -e 's/^[[:space:]]*//' -e 's/[[:space:]]*$//' "$list" | grep -v '^$' || true)
    [[ "$bad" -eq 0 ]] || exit 1
}

if [[ "${1:-}" == "--base" ]]; then
    [[ -n "${2:-}" ]] || { echo "[V3-IP-MOAT]: --base needs a git ref" >&2; exit 1; }
    check_shrinks_vs_base "$2" "$inventory" "[V3-IP-MOAT]"
fi

if [[ "${1:-}" == "--write" ]]; then
    {
        echo "# [V3-IP-MOAT] inventory of public device models and analog fixtures."
        echo "# New Flex/device models go to private w1ne/labwired-ip, never here."
        echo "# Entries may only be REMOVED except the legacy starter migration (see check-ip-moat.sh)."
        list_guarded
    } >"$inventory"
    exit 0
fi

[[ -f "$inventory" ]] || { echo "ip-moat: missing $inventory" >&2; exit 1; }

declare -A known=()
while IFS= read -r line || [[ -n "$line" ]]; do
    [[ -z "$line" || "$line" == \#* ]] && continue
    known["$line"]=1
done <"$inventory"

fail=0
declare -A seen=()
while IFS= read -r path; do
    seen["$path"]=1
    [[ -n "${known[$path]:-}" ]] && continue
    echo "[V3-IP-MOAT] $path is a new device/Flex model or analog fixture in public labwired-core." >&2
    echo "  New models go to private w1ne/labwired-ip. Existing files may be edited or deleted." >&2
    fail=1
done < <(list_guarded)

for path in "${!known[@]}"; do
    if [[ -z "${seen[$path]:-}" ]]; then
        echo "[V3-IP-MOAT] stale inventory entry '$path' (file is gone). Remove it from $inventory." >&2
        fail=1
    fi
done

[[ "$fail" -eq 0 ]] || exit 1
echo "ip-moat: OK (${#known[@]} inventoried public models/fixtures)"
