#!/usr/bin/env bash
# LabWired V3 component sprawl guard.
#
# Fails when crates/core/src/peripherals/components/ holds a *.rs file that is
# neither a generic engine file (declarative_*.rs, rule_machine.rs, mod.rs) nor
# listed in scripts/component-sprawl-allowlist.txt. Also fails when the
# allowlist names a file that no longer exists, so the list can only shrink.
#
# New parts are YAML part-pack descriptors over generic primitives; new Flex/device
# models go to private w1ne/labwired-ip (public core is frozen by [V3-IP-MOAT]).
# No cargo, no dependencies: plain bash + coreutils.
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
components_dir="crates/core/src/peripherals/components"
allowlist_file="scripts/component-sprawl-allowlist.txt"
cd "$root"

# --base REF (PR lanes): the list may only shrink relative to the PR base, so
# a PR cannot whitelist its own new file by appending it here.
check_shrinks_vs_base() {
    local base="$1" list="$2" tag="$3" bad=0
    git rev-parse --verify --quiet "$base^{commit}" >/dev/null \
        || { echo "$tag: --base ref '$base' not found (fetch-depth 0?)" >&2; exit 1; }
    git cat-file -e "$base:$list" 2>/dev/null || return 0   # bootstrap PR
    declare -A base_set=()
    while IFS= read -r l; do base_set["$l"]=1; done < <(git show "$base:$list" | sed -e 's/#.*//' -e 's/^[[:space:]]*//' -e 's/[[:space:]]*$//' | grep -v '^$' || true)
    while IFS= read -r l; do
        if [[ -z "${base_set[$l]:-}" ]]; then
            echo "$tag: '$l' was added to $list; the list may only shrink." >&2
            bad=1
        fi
    done < <(sed -e 's/#.*//' -e 's/^[[:space:]]*//' -e 's/[[:space:]]*$//' "$list" | grep -v '^$' || true)
    [[ "$bad" -eq 0 ]] || exit 1
}

if [[ "${1:-}" == "--base" ]]; then
    [[ -n "${2:-}" ]] || { echo "component-sprawl: --base needs a git ref" >&2; exit 1; }
    check_shrinks_vs_base "$2" "$allowlist_file" "component-sprawl"
fi

if [[ ! -d "$components_dir" ]]; then
    echo "component-sprawl: missing directory $components_dir" >&2
    exit 1
fi
if [[ ! -f "$allowlist_file" ]]; then
    echo "component-sprawl: missing allowlist $allowlist_file" >&2
    exit 1
fi

is_generic() {
    local base="${1##*/}"
    [[ "$base" == declarative_*.rs || "$base" == rule_machine.rs || "$base" == mod.rs ]]
}

# Allowlist entries: paths relative to $components_dir, one per line.
# Blank lines and '#' comments are ignored.
declare -A allowed=()
while IFS= read -r line || [[ -n "$line" ]]; do
    entry="${line%%#*}"
    entry="${entry#"${entry%%[![:space:]]*}"}"
    entry="${entry%"${entry##*[![:space:]]}"}"
    [[ -z "$entry" ]] && continue
    allowed["$entry"]=1
done <"$allowlist_file"

fail=0

while IFS= read -r path; do
    rel="${path#"$components_dir"/}"
    if is_generic "$rel" || [[ -n "${allowed[$rel]:-}" ]]; then
        continue
    fi
    echo "component-sprawl: $components_dir/$rel is a new part-specific .rs file." >&2
    echo "  New parts must be a YAML part-pack descriptor over generic primitives (new Flex/device models live in private w1ne/labwired-ip)." >&2
    fail=1
done < <(find "$components_dir" -type f -name '*.rs' | LC_ALL=C sort)

for rel in "${!allowed[@]}"; do
    if [[ ! -f "$components_dir/$rel" ]]; then
        echo "component-sprawl: stale allowlist entry '$rel' ($components_dir/$rel does not exist)." >&2
        echo "  Remove it from $allowlist_file: the allowlist may only shrink." >&2
        fail=1
    fi
done

if [[ "$fail" -ne 0 ]]; then
    exit 1
fi
echo "component-sprawl: OK (${#allowed[@]} legacy allowlisted files, no new part-specific .rs)"
