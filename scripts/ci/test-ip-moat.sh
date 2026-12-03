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
# without a repin - repinning is only for a new admission.
#
# Binding to the first addition is what closes the repin hole: `--diff-filter=A`
# without `tail` names the *newest* addition, so a PR that deletes and re-adds
# the descriptor could pin its own re-add while the reviewed blob is gone - and
# check-ip-moat.sh --base cannot see it, because the path exists in both trees.
check_pin_binding() {
    local repo="$1" pins approved_blob admitted
    local -a admissions
    if [[ "$(git -C "$repo" rev-parse --is-shallow-repository 2>/dev/null)" != "false" ]]; then
        echo 'test-ip-moat.sh needs a full, non-shallow clone (actions/checkout fetch-depth: 0; git >= 2.15)' >&2
        return 1
    fi
    mapfile -t pins < <(sed -n 's/^ *local approved_starter="\([0-9a-f]\{40\}\)".*$/\1/p' "$repo/scripts/check-ip-moat.sh")
    if [[ ${#pins[@]} -ne 1 ]]; then
        printf 'expected exactly one approved_starter pin in scripts/check-ip-moat.sh, found %d\n' "${#pins[@]}" >&2
        return 1
    fi
    approved_blob="${pins[0]}"
    # --full-history keeps history simplification from hiding an add that later
    # vanished inside a merged side branch. Exactly one admission is required:
    # with two, "the admitted blob" is not a single thing, so the binding fails
    # closed instead of silently preferring the newest one - that preference is
    # the hole a delete/re-add repin walks through.
    mapfile -t admissions < <(git -C "$repo" log --full-history --diff-filter=A --format=%H -- "$starter")
    if [[ ${#admissions[@]} -eq 0 ]]; then
        echo "could not resolve the commit that first added $starter" >&2
        return 1
    fi
    if [[ ${#admissions[@]} -gt 1 ]]; then
        printf 'ambiguous admission history for %s: %d commits added it, expected one\n' \
            "$starter" "${#admissions[@]}" >&2
        return 1
    fi
    admitted="${admissions[0]}"  # exactly one entry, so log order cannot matter
    if ! git -C "$repo" cat-file -e "$admitted:$starter" 2>/dev/null; then
        echo "could not resolve the commit that first added $starter" >&2
        return 1
    fi
    if [[ "$approved_blob" != "$(git -C "$repo" rev-parse "$admitted:$starter")" ]]; then
        printf 'guard pin %s does not match the blob recorded when %s was admitted (%s)\n' \
            "$approved_blob" "$starter" "$admitted" >&2
        printf 'a pin change must accompany a new admission, not an edit of the admitted descriptor\n' >&2
        return 1
    fi
}

# The pin is a fixed 40-hex blob id; assert it is the admitted one before the
# fixtures below replay the admission itself.
check_pin_binding "$root"
approved_blob="$(sed -n 's/^ *local approved_starter="\([0-9a-f]\{40\}\)".*$/\1/p' scripts/check-ip-moat.sh)"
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

# The first-admission binding is the whole point of the block above, and a real
# repo with a single admission cannot distinguish it from the newer-addition
# bug, so prove it on a throwaway repo: add the starter, delete it, re-add it
# with different bytes, then pin the re-add.
# A real repo with one admission cannot distinguish first-admission selection
# from the newer-addition bug, so prove it on throwaway repos.
repin="$(mktemp -d "$root/.ip-moat-repin.XXXXXX")"
trap 'rm -rf -- "$fixture" "$repin"' EXIT
init_repin() {
    mkdir -p "$repin/scripts" "$repin/$(dirname "$starter")"
    git -C "$repin" init -q .
    git -C "$repin" config user.email ip-moat@example.invalid
    git -C "$repin" config user.name ip-moat
}
pin_to() {
    printf '    local approved_starter="%s"\n' "$1" >"$repin/scripts/check-ip-moat.sh"
}

# Case 1: add, delete, re-add. Two admissions are ambiguous, so the binding
# must refuse to pick one (a delete/re-add can never repin itself).
init_repin
printf 'type: pushbutton\nversion: 1\n' >"$repin/$starter"
git -C "$repin" add -A
git -C "$repin" -c commit.gpgsign=false commit -qm 'add starter'
printf 'type: pushbutton\nversion: 2\n' >"$repin/$starter"
readd_blob="$(git -C "$repin" hash-object -w -- "$starter")"
git -C "$repin" rm -qf -- "$starter"
git -C "$repin" -c commit.gpgsign=false commit -qm 'delete starter'
# git rm drops the directory once it is empty, so recreate it for the re-add.
mkdir -p "$repin/$(dirname "$starter")"
printf 'type: pushbutton\nversion: 2\n' >"$repin/$starter"
git -C "$repin" add -A
git -C "$repin" -c commit.gpgsign=false commit -qm 're-add starter'
pin_to "$readd_blob"
if output="$(check_pin_binding "$repin" 2>&1)"; then
    printf 'expected the binding to reject a delete/re-add history\n' >&2
    exit 1
fi
if [[ "$output" != *'ambiguous admission history'* ]]; then
    printf 'expected an ambiguous-admission failure, got:\n%s\n' "$output" >&2
    exit 1
fi

# Case 2: one admission, then a modification. The admitted blob stays the
# bound one, so pinning the current bytes is a regression while pinning the
# admission is accepted.
rm -rf -- "$repin"
repin="$(mktemp -d "$root/.ip-moat-repin.XXXXXX")"
trap 'rm -rf -- "$fixture" "$repin"' EXIT
init_repin
printf 'type: pushbutton\nversion: 1\n' >"$repin/$starter"
git -C "$repin" add -A
git -C "$repin" -c commit.gpgsign=false commit -qm 'add starter'
admitted_blob="$(git -C "$repin" rev-parse "HEAD:$starter")"
printf 'type: pushbutton\nversion: 2\n' >"$repin/$starter"
git -C "$repin" add -A
git -C "$repin" -c commit.gpgsign=false commit -qm 'correct the starter'
moved_blob="$(git -C "$repin" rev-parse "HEAD:$starter")"
if [[ "$admitted_blob" == "$moved_blob" ]]; then
    echo 'fixture error: the modification did not change the blob' >&2
    exit 1
fi
pin_to "$moved_blob"
if output="$(check_pin_binding "$repin" 2>&1)"; then
    printf 'expected the binding to reject a pin of the post-admission bytes\n' >&2
    exit 1
fi
if [[ "$output" != *'does not match the blob recorded when'* ]]; then
    printf 'expected a first-admission mismatch, got:\n%s\n' "$output" >&2
    exit 1
fi
pin_to "$admitted_blob"
if ! check_pin_binding "$repin"; then
    echo 'expected the binding to accept the admitted blob' >&2
    exit 1
fi
echo 'ip-moat: the pin binds the admitted blob: ambiguous delete/re-add refused, post-admission bytes refused, admission accepted'
