#!/usr/bin/env bash
set -euo pipefail

# Builds, bundles, and signs `Pigcode Browser Engine.app` (CEF 156 OSR, proprietary_codecs=false)
# into `~/Library/Application Support/Pigcode/browser-engine/current/` (or `$1`).

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
SIDECAR_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"
DEST_ROOT="${1:-$HOME/Library/Application Support/Pigcode/browser-engine/current}"
MANIFEST="$SIDECAR_DIR/Cargo.toml"

export CEF_PATH="${CEF_PATH:-$HOME/.local/share/cef}"
mkdir -p "$CEF_PATH"

TARGET_DIR="${PIGCODE_CEF_TARGET_DIR:-$SIDECAR_DIR/target}"

echo "Building pigcode-cef-engine (--release)..."
cargo build -j 4 --release --manifest-path "$MANIFEST" --target-dir "$TARGET_DIR" --bins

MAIN_BIN="$TARGET_DIR/release/pigcode-cef-engine"
HELPER_BIN="$TARGET_DIR/release/pigcode-cef-engine-helper"
CEF_DIR="$("$MAIN_BIN" --print-cef-dir)"
if [[ -z "$CEF_DIR" || ! -d "$CEF_DIR/Chromium Embedded Framework.framework" ]]; then
  echo "ERROR: Chromium Embedded Framework.framework not found under CEF_DIR='$CEF_DIR'" >&2
  exit 1
fi

STAGE="$DEST_ROOT.staging.$$"
APP="$STAGE/Pigcode Browser Engine.app"
rm -rf "$STAGE"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Frameworks" "$APP/Contents/Resources"

cp "$MAIN_BIN" "$APP/Contents/MacOS/pigcode-cef-engine"

cat > "$APP/Contents/Info.plist" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>CFBundleName</key><string>pigcode-cef-engine</string>
  <key>CFBundleDisplayName</key><string>Pigcode Browser Engine</string>
  <key>CFBundleIdentifier</key><string>dev.pigcode.browser-engine</string>
  <key>CFBundleExecutable</key><string>pigcode-cef-engine</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleVersion</key><string>156.4.0</string>
  <key>CFBundleShortVersionString</key><string>156.4.0</string>
  <key>LSMinimumSystemVersion</key><string>13.0</string>
  <key>LSUIElement</key><string>1</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>LSEnvironment</key><dict>
    <key>MallocNanoZone</key><string>0</string>
  </dict>
</dict></plist>
PLIST
/usr/bin/plutil -convert xml1 "$APP/Contents/Info.plist"

echo "Copying Chromium Embedded Framework.framework..."
ditto "$CEF_DIR/Chromium Embedded Framework.framework" "$APP/Contents/Frameworks/Chromium Embedded Framework.framework"
# Keep en.lproj & zh_CN.lproj; trim unused locales to reduce footprint.
find "$APP/Contents/Frameworks/Chromium Embedded Framework.framework/Resources" \
  -maxdepth 1 -name '*.lproj' ! -name 'en.lproj' ! -name 'zh_CN.lproj' -exec rm -rf {} +

SIGN_ID="${MAC_APP_SIGN:--}"

for SUFFIX in "Helper" "Helper (GPU)" "Helper (Renderer)" "Helper (Plugin)" "Helper (Alerts)"; do
  HNAME="pigcode-cef-engine $SUFFIX"
  HAPP="$APP/Contents/Frameworks/$HNAME.app"
  mkdir -p "$HAPP/Contents/MacOS"
  cp "$HELPER_BIN" "$HAPP/Contents/MacOS/$HNAME"
  ID_SUFFIX="$(echo "$SUFFIX" | tr ' ()' '-' | tr '[:upper:]' '[:lower:]' | sed 's/--*/-/g; s/-$//')"
  cat > "$HAPP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>CFBundleName</key><string>$HNAME</string>
  <key>CFBundleDisplayName</key><string>$HNAME</string>
  <key>CFBundleIdentifier</key><string>dev.pigcode.browser-engine.$ID_SUFFIX</string>
  <key>CFBundleExecutable</key><string>$HNAME</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleVersion</key><string>156.4.0</string>
  <key>CFBundleShortVersionString</key><string>156.4.0</string>
  <key>LSMinimumSystemVersion</key><string>13.0</string>
  <key>LSUIElement</key><string>1</string>
  <key>LSEnvironment</key><dict>
    <key>MallocNanoZone</key><string>0</string>
  </dict>
</dict></plist>
PLIST
  /usr/bin/plutil -convert xml1 "$HAPP/Contents/Info.plist"
  codesign --force --sign "$SIGN_ID" "$HAPP" >/dev/null 2>&1 || codesign --force --sign - "$HAPP" >/dev/null 2>&1 || true
done

codesign --force --deep --sign "$SIGN_ID" "$APP/Contents/Frameworks/Chromium Embedded Framework.framework" >/dev/null 2>&1 \
  || codesign --force --deep --sign - "$APP/Contents/Frameworks/Chromium Embedded Framework.framework" >/dev/null 2>&1 || true
codesign --force --sign "$SIGN_ID" "$APP" >/dev/null 2>&1 || codesign --force --sign - "$APP" >/dev/null 2>&1 || true

mkdir -p "$(dirname "$DEST_ROOT")"
rm -rf "$DEST_ROOT.old"
[[ -d "$DEST_ROOT" ]] && mv "$DEST_ROOT" "$DEST_ROOT.old"
mv "$STAGE" "$DEST_ROOT"
rm -rf "$DEST_ROOT.old"

echo "Installed real CEF OSR engine: $DEST_ROOT/Pigcode Browser Engine.app"
