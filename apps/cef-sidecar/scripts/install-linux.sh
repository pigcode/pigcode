#!/usr/bin/env bash
# Builds and installs the real Chromium (CEF 156, proprietary_codecs=false) OSR Sidecar on Linux
# into "${XDG_DATA_HOME:-$HOME/.local/share}/pigcode/browser-engine/current".
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
DATA_HOME="${XDG_DATA_HOME:-$HOME/.local/share}"
INSTALL_DIR="$DATA_HOME/pigcode/browser-engine/current"

echo "Building pigcode-cef-engine (--release)..."
(cd "$ROOT_DIR" && cargo build --release --bin pigcode-cef-engine)

BIN_PATH="$ROOT_DIR/target/release/pigcode-cef-engine"
CEF_DIR="$("$BIN_PATH" --print-cef-dir)"
if [[ -z "$CEF_DIR" || ! -d "$CEF_DIR" ]]; then
  echo "error: CEF runtime directory not found (got '$CEF_DIR')" >&2
  exit 1
fi

rm -rf "$INSTALL_DIR"
mkdir -p "$INSTALL_DIR/locales"

cp "$BIN_PATH" "$INSTALL_DIR/pigcode-cef-engine"
chmod +x "$INSTALL_DIR/pigcode-cef-engine"

# Copy dynamically linked CEF shared libraries and essential runtime resources.
for f in libcef.so libEGL.so libGLESv2.so libvk_swiftshader.so libvulkan.so.1 \
         vk_swiftshader_icd.json v8_context_snapshot.bin icudtl.dat \
         chrome_100_percent.pak chrome_200_percent.pak resources.pak; do
  if [[ -f "$CEF_DIR/$f" ]]; then
    cp -a "$CEF_DIR/$f" "$INSTALL_DIR/"
  fi
done
for loc in en-US.pak zh-CN.pak; do
  if [[ -f "$CEF_DIR/locales/$loc" ]]; then
    cp -a "$CEF_DIR/locales/$loc" "$INSTALL_DIR/locales/"
  fi
done

echo "Installed real CEF OSR engine (Linux): $INSTALL_DIR/pigcode-cef-engine"
