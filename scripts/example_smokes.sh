#!/usr/bin/env bash
# Run every example smoke/test whose firmware ELF is available, asserting each
# demo actually works (real output, not a stub). Examples are the user-facing
# labs (web playground + CLI), and they rot silently when nothing runs them —
# this is the autocheck that keeps them honest.
#
# For each examples/<name>/{*smoke*,test*}.yaml whose referenced firmware ELF
# exists on disk, run `labwired test` and collect pass/fail. Examples whose ELF
# is NOT committed/built are reported as UNCOVERED (visible, not silent) so the
# coverage gap is obvious in the nightly summary.
#
# Exit non-zero if any runnable example fails. Uncovered examples do not fail
# the run by default (pass --strict to also fail when an example is uncovered).
set -uo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT" || exit 1

STRICT=0
[ "${1:-}" = "--strict" ] && STRICT=1

if [ -n "${LABWIRED_BIN:-}" ]; then
  CLI_BIN="$LABWIRED_BIN"
else
  TARGET_DIR="${CARGO_TARGET_DIR:-$ROOT/target}"
  CLI_BIN="$TARGET_DIR/release/labwired"
  cargo build -q --release -p labwired-cli || exit $?
fi
if [ ! -x "$CLI_BIN" ]; then
  echo "ERROR: labwired binary is not executable: $CLI_BIN" >&2
  exit 127
fi
OUT_ROOT="${OUT_DIR:-out/example-smokes}"
mkdir -p "$OUT_ROOT"

pass=0 fail=0 uncovered=0
failed_names=()

echo "## Example smoke coverage"
echo
printf '%-30s %-10s %s\n' "EXAMPLE" "RESULT" "SCRIPT"
printf '%-30s %-10s %s\n' "-------" "------" "------"

for yaml in examples/*/*smoke*.yaml examples/*/test*.yaml; do
  [ -f "$yaml" ] || continue
  dir="$(dirname "$yaml")"
  name="$(basename "$dir")"
  # firmware path is relative to the yaml's directory
  fw_rel="$(grep -E '^\s*firmware:' "$yaml" | head -1 | sed -E 's/.*firmware:[[:space:]]*"?([^"]*)"?.*/\1/')"
  fw_path="$dir/${fw_rel#./}"
  if [ ! -f "$fw_path" ]; then
    printf '%-30s %-10s %s\n' "$name" "UNCOVERED" "$(basename "$yaml") (no ELF: $fw_rel)"
    uncovered=$((uncovered + 1))
    continue
  fi
  od="$OUT_ROOT/$name-$(basename "$yaml" .yaml)"
  cli=("$CLI_BIN")
  case "$yaml" in
    examples/esp32c2/esp-hal-uart-async-smoke.yaml|examples/esp32c3-hello-world/esp-hal-uart-async-smoke.yaml)
      # Time every UART1 wakeup. Coalescing SYSTIMER reads can skip to the
      # read timeout (tests/fixtures/esp32c2-esp-hal-uart-async.md).
      cli=(env LABWIRED_IDLE_FAST_FORWARD=0 "$CLI_BIN")
      ;;
  esac
  if "${cli[@]}" test --script "$yaml" --output-dir "$od" --no-uart-stdout >/dev/null 2>&1; then
    printf '%-30s %-10s %s\n' "$name" "PASS" "$(basename "$yaml")"
    pass=$((pass + 1))
  else
    printf '%-30s %-10s %s\n' "$name" "FAIL" "$(basename "$yaml")"
    fail=$((fail + 1))
    failed_names+=("$name/$(basename "$yaml")")
  fi
done

echo
echo "Passed: $pass   Failed: $fail   Uncovered (no committed ELF): $uncovered"
if [ "$fail" -gt 0 ]; then
  echo "FAILED: ${failed_names[*]}"
  exit 1
fi
if [ "$STRICT" -eq 1 ] && [ "$uncovered" -gt 0 ]; then
  echo "STRICT: $uncovered example(s) have no committed ELF and were not run."
  exit 2
fi
exit 0
