#!/usr/bin/env bash
# Builds and installs the real Chromium (CEF 156, proprietary_codecs=false) OSR Sidecar on Linux
# into "${XDG_DATA_HOME:-$HOME/.local/share}/pigcode/browser-engine/current".
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
DATA_HOME="${XDG_DATA_HOME:-$HOME/.local/share}"
INSTALL_DIR="${1:-$DATA_HOME/pigcode/browser-engine/current}"

echo "Building pigcode-cef-engine and its subprocess helper (--release)..."
(cd "$ROOT_DIR" && cargo build --locked --release --bins --target-dir "$ROOT_DIR/target")

BIN_PATH="$ROOT_DIR/target/release/pigcode-cef-engine"
HELPER_PATH="$ROOT_DIR/target/release/pigcode-cef-engine-helper"
CEF_DIR="$("$BIN_PATH" --print-cef-dir)"
if [[ -z "$CEF_DIR" || ! -d "$CEF_DIR" ]]; then
  echo "error: CEF runtime directory not found (got '$CEF_DIR')" >&2
  exit 1
fi

python3 "$ROOT_DIR/scripts/stage-runtime.py" linux "$CEF_DIR" "$(dirname "$BIN_PATH")" "$INSTALL_DIR"
echo "Installed real CEF OSR engine (Linux): $INSTALL_DIR/pigcode-cef-engine"
