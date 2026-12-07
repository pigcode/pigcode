#!/usr/bin/env bash
# Builds and installs the real Chromium (CEF 156, proprietary_codecs=false) OSR Sidecar on Linux
# into "${XDG_DATA_HOME:-$HOME/.local/share}/pigcode/browser-engine/current".
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
DATA_HOME="${XDG_DATA_HOME:-$HOME/.local/share}"
INSTALL_DIR="${1:-$DATA_HOME/pigcode/browser-engine/current}"

echo "Building pigcode-cef-engine and its subprocess helper (--release)..."
BUILD_JSON="$(mktemp "${TMPDIR:-/tmp}/pigcode-cef-build.XXXXXX.jsonl")"
cleanup_build_json() { rm -f "$BUILD_JSON"; }
trap cleanup_build_json EXIT
(cd "$ROOT_DIR" && cargo build --locked --release --bins --target-dir "$ROOT_DIR/target" --message-format=json-render-diagnostics >"$BUILD_JSON")

BIN_PATH="$ROOT_DIR/target/release/pigcode-cef-engine"
CEF_DIR="$(python3 "$ROOT_DIR/scripts/stage-runtime.py" --extract-cef-dir "$BUILD_JSON")"
if [[ -z "$CEF_DIR" || ! -d "$CEF_DIR" ]]; then
  echo "error: CEF runtime directory not found (got '$CEF_DIR')" >&2
  exit 1
fi

python3 "$ROOT_DIR/scripts/stage-runtime.py" linux "$CEF_DIR" "$(dirname "$BIN_PATH")" "$INSTALL_DIR"
echo "Installed real CEF OSR engine (Linux): $INSTALL_DIR/pigcode-cef-engine"
