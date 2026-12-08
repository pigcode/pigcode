#!/usr/bin/env bash
# Run inside a dedicated Xvfb display to exercise the installed desktop entry point.
set -euo pipefail

test_dir=$(mktemp -d)
export PIGCODE_PROFILE_DIR="$test_dir/profile" XDG_CONFIG_HOME="$test_dir/config"
export XDG_CACHE_HOME="$test_dir/cache" XDG_DATA_HOME="$test_dir/data"
/opt/pigcode/pigcode-desktop >"$test_dir/desktop.log" 2>&1 &
desktop_pid=$!
cleanup() {
  kill "$desktop_pid" 2>/dev/null || true
  wait "$desktop_pid" 2>/dev/null || true
  rm -rf -- "$test_dir"
}
trap cleanup EXIT

for _ in {1..300}; do
  if xwininfo -root -tree | grep -Ei '"Pigcode[^"]*"' >/dev/null; then
    echo "Debian package: installed Pigcode Desktop opened its X11 window"
    exit 0
  fi
  kill -0 "$desktop_pid" 2>/dev/null || break
  sleep 0.1
done
cat "$test_dir/desktop.log" >&2
exit 1
