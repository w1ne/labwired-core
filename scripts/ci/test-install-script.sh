#!/usr/bin/env bash
# Tests for scripts/install.sh — the file every `curl … | sh` executes.
#
# They are fast and touch the network only to prove a missing archive 404s, so
# they can run on every PR. They cover
# the three ways the installer failed a user in August 2026:
#   1. it resolved "latest" to a release that carries no CLI archive,
#   2. it treated a missing archive as consent to install a Rust toolchain,
#   3. it reported success for a binary that could not start.
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
script="$repo_root/scripts/install.sh"
failures=0
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

# `grep -q` inverted, as a named helper: `check` takes a command, and a bare
# `! grep …` cannot be passed as one.
lacks() { ! grep -qi -- "$1" "$2"; }

check() {
  local description=$1
  shift
  if "$@"; then
    printf 'ok   %s\n' "$description"
  else
    printf 'FAIL %s\n' "$description" >&2
    failures=$((failures + 1))
  fi
}

# ── 1. Syntax, in the shells the published command can land in ────────────────
check "parses as POSIX sh" sh -n "$script"
if command -v dash >/dev/null 2>&1; then
  check "parses as dash" dash -n "$script"
fi
if command -v bash >/dev/null 2>&1; then
  check "parses as bash" bash -n "$script"
fi

# ── 2. "latest" means the newest CLI release, not the newest release ──────────
# This fixture is the shape that broke it: an asset-only demo-firmware release
# published after the last CLI release, so it sorts first in the API response.
cat > "$tmp/releases.json" <<'JSON'
[
  { "tag_name": "firmware-demos-v3", "prerelease": false },
  { "tag_name": "firmware-demos-v2", "prerelease": false },
  { "tag_name": "v0.21.0", "prerelease": false },
  { "tag_name": "v0.20.0", "prerelease": false }
]
JSON

selector() {
  # Kept character-identical to resolve_version() in install.sh.
  sed -n 's/.*"tag_name": *"\(v[0-9][0-9]*\.[0-9][0-9]*\.[0-9][0-9]*\)".*/\1/p' | head -1
}

selected="$(selector < "$tmp/releases.json")"
check "picks v0.21.0 over a newer firmware-demos release (got '$selected')" \
  test "$selected" = "v0.21.0"

check "the selector in install.sh is the one under test here" \
  grep -Fq 's/.*"tag_name": *"\(v[0-9][0-9]*\.[0-9][0-9]*\.[0-9][0-9]*\)".*/\1/p' "$script"

# The API allows 60 unauthenticated requests an hour per address, so resolving
# through it makes an install fail on a shared address for reasons that have
# nothing to do with the machine. The install canary hit exactly that on its
# first run: macOS and Ubuntu 22.04 legs died with "could not resolve a CLI
# release" while the identical Ubuntu 24.04 leg installed fine.
check "latest resolves through the un-rate-limited web redirect first" \
  grep -Fq 'releases/latest' "$script"
check "the redirect is read from the effective URL, not a parsed body" \
  grep -Fq 'url_effective' "$script"

no_release="$(printf '[{"tag_name":"firmware-demos-v3"}]' | selector || true)"
check "an API response with no CLI release selects nothing (got '$no_release')" \
  test -z "$no_release"

# ── 3. A non-release tag is refused before any network call ──────────────────
set +e
out="$(LABWIRED_VERSION=firmware-demos-v3 LABWIRED_TELEMETRY=0 LABWIRED_NO_MODIFY_PATH=1 \
        LABWIRED_INSTALL_DIR="$tmp/bin" sh "$script" 2>&1)"
code=$?
set -e
check "a non-release version pin exits non-zero" test "$code" -ne 0
check "a non-release version pin says what a valid pin looks like" \
  grep -q "must be a release tag" <<<"$out"

# ── 4. A missing archive never installs a toolchain on its own ───────────────
set +e
out="$(LABWIRED_VERSION=v0.0.0 LABWIRED_TELEMETRY=0 LABWIRED_NO_MODIFY_PATH=1 \
        LABWIRED_INSTALL_DIR="$tmp/bin" sh "$script" 2>&1)"
code=$?
set -e
check "a missing archive exits non-zero" test "$code" -ne 0
check "a missing archive asks before building from source" \
  grep -q "LABWIRED_FROM_SOURCE=1" <<<"$out"
printf '%s' "$out" > "$tmp/missing-archive.out"
check "a missing archive does not install rustup behind the user's back" \
  lacks "installing via rustup" "$tmp/missing-archive.out"

# ── 5. Verification runs the binary, and reports what it saw ────────────────
check "the installer runs the binary it installed" grep -q 'verify_install' "$script"
check "a binary that cannot start is a failed install" \
  grep -q 'die glibc_missing' "$script"

# ── 6. "latest" must carry this platform's CLI archive ───────────────────────
# On 2026-12-06 the GitHub Action's v1.0.3 release — same tag shape, zero
# assets — became "latest", and every unpinned install died with "No prebuilt
# binary for linux-x86_64 at v1.0.3". Offline: `curl` and `uname` are PATH
# shims, every curl call is logged, and the GitHub side is a directory of
# archives plus a release-list fixture.
stub="$tmp/stub"
mkdir -p "$stub/bin" "$stub/assets" "$stub/pkg"
cat > "$stub/bin/uname" <<'SH'
#!/bin/sh
case "$1" in -s) echo Linux ;; -m) echo x86_64 ;; *) echo Linux ;; esac
SH
cat > "$stub/bin/curl" <<'SH'
#!/bin/sh
printf '%s\n' "$*" >> "$STUB_DIR/calls.log"
out=""
for a in "$@"; do
  case "$a" in
    -o) next=out ;;
    *) [ "${next:-}" = out ] && out="$a"; next="" ;;
  esac
  url="$a"
done
case "$url" in
  */releases/latest)
    printf 'https://github.com/w1ne/labwired-core/releases/tag/%s' "$STUB_LATEST" ;;
  https://api.github.com/*/releases\?*)
    cat "$STUB_DIR/releases.json" ;;
  */releases/download/*)
    f="$STUB_DIR/assets/${url##*/}"
    case "$*" in
      *http_code*) if [ -f "$f" ]; then printf 200; else printf 404; exit 22; fi ;;
      *) [ -f "$f" ] || exit 22; cp "$f" "$out" ;;
    esac ;;
  *) exit 22 ;;
esac
SH
chmod +x "$stub/bin/uname" "$stub/bin/curl"
printf '#!/bin/sh\necho "labwired 1.0.2"\n' > "$stub/pkg/labwired"
chmod +x "$stub/pkg/labwired"
tar -czf "$stub/assets/labwired-v1.0.2-linux-x86_64.tar.gz" -C "$stub/pkg" labwired
# Real API shape: one field per line, the Action release first with no assets.
cat > "$stub/releases.json" <<'JSON'
[
  {
    "tag_name": "v1.0.3",
    "assets": []
  },
  {
    "tag_name": "v1.0.2",
    "assets": [
      {
        "name": "labwired-v1.0.2-linux-x86_64.tar.gz",
        "browser_download_url": "https://github.com/w1ne/labwired-core/releases/download/v1.0.2/labwired-v1.0.2-linux-x86_64.tar.gz"
      }
    ]
  }
]
JSON

run_stubbed() {
  : > "$stub/calls.log"
  set +e
  out="$(PATH="$stub/bin:$PATH" STUB_DIR="$stub" STUB_LATEST="$1" HOME="$tmp/home" \
          LABWIRED_TELEMETRY=0 LABWIRED_NO_MODIFY_PATH=1 \
          LABWIRED_INSTALL_DIR="$tmp/stub-bin-$1" sh "$script" 2>&1)"
  code=$?
  set -e
}
api_calls() { grep -c 'api.github.com' "$stub/calls.log" || true; }

run_stubbed v1.0.3
check "latest without a CLI archive falls back to the newest release with one (exit $code)" \
  test "$code" -eq 0
check "the fallback installs v1.0.2 from its prebuilt archive" \
  grep -q "Installed prebuilt labwired v1.0.2" <<<"$out"
calls="$(api_calls)"
check "the fallback reads the release list exactly once (got $calls)" test "$calls" -eq 1

run_stubbed v1.0.2
check "latest with a CLI archive installs it (exit $code)" test "$code" -eq 0
calls="$(api_calls)"
check "latest with a CLI archive spends no API request (got $calls)" test "$calls" -eq 0

printf '[\n  {\n    "tag_name": "v1.0.3",\n    "assets": []\n  }\n]\n' > "$stub/releases.json"
run_stubbed v1.0.3
check "no release with a CLI archive is still no_cli_release (exit $code)" \
  test "$code" -ne 0
check "no release with a CLI archive keeps the pin advice" \
  grep -q "Could not resolve a CLI release" <<<"$out"

# An explicit pin is used verbatim: no probe, no list, straight to download.
: > "$stub/calls.log"
set +e
out="$(PATH="$stub/bin:$PATH" STUB_DIR="$stub" HOME="$tmp/home" LABWIRED_VERSION=v1.0.3 \
        LABWIRED_TELEMETRY=0 LABWIRED_NO_MODIFY_PATH=1 \
        LABWIRED_INSTALL_DIR="$tmp/stub-bin-pin" sh "$script" 2>&1)"
set -e
check "a pinned version is not probed or re-resolved" \
  lacks "http_code\|api.github.com\|releases/latest" "$stub/calls.log"
check "a pinned version without an archive still reports it by name" \
  grep -q "No prebuilt binary for linux-x86_64 at v1.0.3" <<<"$out"

if [ "$failures" -ne 0 ]; then
  printf '\ninstall.sh contract failed with %d issue(s).\n' "$failures" >&2
  exit 1
fi
printf '\ninstall.sh contract passed.\n'
