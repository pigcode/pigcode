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
cargo build -j 4 --locked --release --manifest-path "$MANIFEST" --target-dir "$TARGET_DIR" --bins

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

# Bundle mandatory Chromium & CEF third-party license notices inside the app bundle.
if [[ -f "$CEF_DIR/CREDITS.html" ]]; then
  cp "$CEF_DIR/CREDITS.html" "$APP/Contents/Resources/CREDITS.html"
else
  echo "ERROR: CREDITS.html not found under CEF_DIR='$CEF_DIR'" >&2
  exit 1
fi
if [[ -f "$CEF_DIR/LICENSE.txt" ]]; then
  cp "$CEF_DIR/LICENSE.txt" "$APP/Contents/Resources/CEF_LICENSE.txt"
else
  cp "$SIDECAR_DIR/THIRD_PARTY_CEF_LICENSE.txt" "$APP/Contents/Resources/CEF_LICENSE.txt"
fi

SIGN_ID="${MAC_APP_SIGN:--}"
SIGN_OPTIONS=()
if [[ "$SIGN_ID" != "-" ]]; then SIGN_OPTIONS+=(--options runtime --timestamp); fi
cat > "$STAGE/helper-entitlements.plist" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict><key>com.apple.security.cs.allow-jit</key><true/></dict></plist>
PLIST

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
  codesign --force ${SIGN_OPTIONS[@]+"${SIGN_OPTIONS[@]}"} --entitlements "$STAGE/helper-entitlements.plist" --sign "$SIGN_ID" "$HAPP/Contents/MacOS/$HNAME"
  codesign --force ${SIGN_OPTIONS[@]+"${SIGN_OPTIONS[@]}"} --entitlements "$STAGE/helper-entitlements.plist" --sign "$SIGN_ID" "$HAPP"
done

# Sign Chromium Embedded Framework inside-out (never use deprecated `codesign --deep`).
CEF_FW="$APP/Contents/Frameworks/Chromium Embedded Framework.framework"
if [[ -d "$CEF_FW/Libraries" ]]; then
  while IFS= read -r -d '' dylib; do
    codesign --force ${SIGN_OPTIONS[@]+"${SIGN_OPTIONS[@]}"} --sign "$SIGN_ID" "$dylib"
  done < <(find "$CEF_FW/Libraries" -type f \( -name '*.dylib' -o -name '*.so' \) -print0)
fi
codesign --force ${SIGN_OPTIONS[@]+"${SIGN_OPTIONS[@]}"} --sign "$SIGN_ID" "$CEF_FW/Chromium Embedded Framework"
codesign --force ${SIGN_OPTIONS[@]+"${SIGN_OPTIONS[@]}"} --sign "$SIGN_ID" "$CEF_FW"
codesign --force ${SIGN_OPTIONS[@]+"${SIGN_OPTIONS[@]}"} --sign "$SIGN_ID" "$APP/Contents/MacOS/pigcode-cef-engine"
codesign --force ${SIGN_OPTIONS[@]+"${SIGN_OPTIONS[@]}"} --sign "$SIGN_ID" "$APP"
codesign --verify --deep --strict "$APP"
rm "$STAGE/helper-entitlements.plist"

mkdir -p "$(dirname "$DEST_ROOT")"
rm -rf "$DEST_ROOT.old"
[[ -d "$DEST_ROOT" ]] && mv "$DEST_ROOT" "$DEST_ROOT.old"
mv "$STAGE" "$DEST_ROOT"
rm -rf "$DEST_ROOT.old"

echo "Installed real CEF OSR engine: $DEST_ROOT/Pigcode Browser Engine.app"
