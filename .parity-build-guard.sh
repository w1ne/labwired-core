#!/usr/bin/env bash
set -u
check_disk() {
  local root_free data_free
  root_free=$(df -B1 --output=avail / | tail -1)
  data_free=$(df -B1 --output=avail /data | tail -1)
  if (( root_free < 25 * 1024**3 || data_free < 60 * 1024**3 )); then
    printf 'DISK GUARD STOP: /=%s bytes /data=%s bytes\n' "$root_free" "$data_free" >&2
    return 1
  fi
}
check_disk || exit 99
mkdir -p "$PWD/target" || exit 1
setsid nice -n 19 ionice -c 3 env CARGO_BUILD_JOBS=2 CARGO_TARGET_DIR="$PWD/target" RUSTC_WRAPPER= "$@" &
build_pid=$!
trap 'kill -TERM -- "-$build_pid" 2>/dev/null || true; wait "$build_pid" 2>/dev/null || true; exit 130' INT TERM
while kill -0 "$build_pid" 2>/dev/null; do
  if ! check_disk; then
    kill -TERM -- "-$build_pid" 2>/dev/null || true
    wait "$build_pid" 2>/dev/null || true
    exit 99
  fi
  sleep 2
done
wait "$build_pid"
result=$?
trap - INT TERM
check_disk || exit 99
exit "$result"
