#!/usr/bin/env bash
# Exercise the one-time admission against the inventory before the button cutover.
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$root"
git_dir="$(git rev-parse --absolute-git-dir)"
base=a4e26ce3eefa7c6a07c22c0d5d7ae293e71dc2c2
starter=configs/devices/pushbutton.yaml
legacy=crates/core/src/peripherals/components/button.rs
inventory=scripts/ip-moat-inventory.txt
# Single source of truth: read the pin from the guard instead of keeping a
# second copy, so the two cannot drift apart. The pin is checked against the
# blob recorded by the *first* admission of the starter (immutable history),
# never against the working tree, so the descriptor stays fixable or migratable
# without a repin - repinning is only for a new admission. Binding to the oldest
# addition matters: `git log -1 --diff-filter=A` names the newest one, so a PR
# that deletes and re-adds the descriptor could repin to its own re-add.
if [[ "$(git rev-parse --is-shallow-repository)" != "false" ]]; then
    echo 'test-ip-moat.sh needs full history (actions/checkout fetch-depth: 0)' >&2
    exit 1
fi
mapfile -t pins < <(sed -n 's/^ *local approved_starter="\([0-9a-f]\{40\}\)".*$/\1/p' scripts/check-ip-moat.sh)
if [[ ${#pins[@]} -ne 1 ]]; then
    printf 'expected exactly one approved_starter pin in scripts/check-ip-moat.sh, found %d\n' "${#pins[@]}" >&2
    exit 1
fi
approved_blob="${pins[0]}"
admitted="$(git log --diff-filter=A --format=%H -- "$starter" | tail -n 1)"
if [[ -z "$admitted" ]] || ! git cat-file -e "$admitted:$starter" 2>/dev/null; then
    echo "could not resolve the commit that first added $starter" >&2
    exit 1
fi
if [[ "$approved_blob" != "$(git rev-parse "$admitted:$starter")" ]]; then
    printf 'guard pin %s does not match the blob recorded when %s was admitted (%s)\n' \
        "$approved_blob" "$starter" "$admitted" >&2
    printf 'a pin change must accompany a new admission, not an edit of the admitted descriptor\n' >&2
    exit 1
fi
if [[ -f "$starter" && "$approved_blob" != "$(git hash-object --no-filters -- "$starter")" ]]; then
    echo "note: $starter has moved on since admission; this test replays the historical blob"
fi
fixture="$(mktemp -d "$root/.ip-moat-test.XXXXXX")"
trap 'rm -rf -- "$fixture"' EXIT

mkdir -p "$fixture/scripts" "$fixture/configs/devices" \
    "$fixture/crates/core/tests/fixtures/analog_ngspice" "$fixture/$(dirname "$legacy")"
cp scripts/check-ip-moat.sh "$fixture/scripts/"
# Read the approved bytes from Git so later edits to inventoried files leave
# the historical admission test intact.
git cat-file blob "$approved_blob" >"$fixture/$starter"
printf '%s\n' "$starter" >"$fixture/$inventory"

run_guard() {
    GIT_DIR="$git_dir" GIT_WORK_TREE="$fixture" bash "$fixture/scripts/check-ip-moat.sh" --base "$base"
}

expect_rejection() {
    local message="$1" output
    if output="$(run_guard 2>&1)" || [[ "$output" != *"$message"* ]]; then
        printf 'Expected rejection containing %s\n%s\n' "$message" "$output" >&2
        exit 1
    fi
}

run_guard

printf '\n# different blob\n' >>"$fixture/$starter"
expect_rejection 'does not match the approved starter blob'
git cat-file blob "$approved_blob" >"$fixture/$starter"

git show "$base:$legacy" >"$fixture/$legacy"
expect_rejection "'$starter' was added"
rm -- "$fixture/$legacy"

added=configs/devices/unrelated.yaml
printf 'type: unrelated\n' >"$fixture/$added"
printf '%s\n' "$added" >>"$fixture/$inventory"
expect_rejection "'$added' was added"
echo 'ip-moat: admission regression checks passed'
