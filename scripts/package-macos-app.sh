#!/usr/bin/env bash
# Packages Pigcode Desktop (`Pigcode.app`) and headless host CLI (`pigcode`) on macOS,
# with optional Apple Developer ID code-signing, DMG creation, and notarization.
#
# Usage:
#   ./scripts/package-macos-app.sh \
#     --version v0.1.0 \
#     --target aarch64-apple-darwin \
#     --bin-dir target/aarch64-apple-darwin/release \
#     --cef-dir <staged CEF directory> --dist-dir dist
#
# Optional environment variables:
#   APPLE_SIGNING_IDENTITY          Developer ID Application identity (enables codesign + .dmg)
#   APPLE_NOTARY_KEYCHAIN_PROFILE   `notarytool` keychain profile name (enables notarization)
#   APPLE_ID                        Apple ID email (alternative to keychain profile)
#   APPLE_TEAM_ID                   Apple Developer Team ID
#   APPLE_APP_SPECIFIC_PASSWORD     App-specific password for notarization
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"

VERSION="dry-run"
TARGET="aarch64-apple-darwin"
BIN_DIR=""
DIST_DIR=""
CEF_DIR=""

usage() {
  cat <<'EOF'
Usage: package-macos-app.sh [OPTIONS]
  --version <LABEL>     Release version label (e.g. v0.1.0, v0.1.0-rc.1, dry-run)
  --target <TRIPLE>     Rust target triple (default: aarch64-apple-darwin)
  --bin-dir <DIR>       Directory containing compiled `pigcode-desktop` and `pigcode` binaries
  --cef-dir <DIR>       Directory containing the staged Pigcode Browser Engine.app
  --dist-dir <DIR>      Output directory for packaged archives and SHA256SUMS
  --repo-root <DIR>     Pigcode repository root (default: parent of scripts/)
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --version)
      VERSION="${2:?missing value for --version}"
      shift 2
      ;;
    --target)
      TARGET="${2:?missing value for --target}"
      shift 2
      ;;
    --bin-dir)
      BIN_DIR="${2:?missing value for --bin-dir}"
      shift 2
      ;;
    --cef-dir)
      CEF_DIR="${2:?missing CEF directory}"
      shift 2
      ;;
    --dist-dir)
      DIST_DIR="${2:?missing value for --dist-dir}"
      shift 2
      ;;
    --repo-root)
      REPO_ROOT="${2:?missing value for --repo-root}"
      shift 2
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      echo "package-macos-app.sh: unknown argument: $1" >&2
      usage >&2
      exit 2
      ;;
  esac
done

if [[ -z "${BIN_DIR}" ]]; then
  BIN_DIR="${REPO_ROOT}/target/${TARGET}/release"
fi
if [[ -z "${DIST_DIR}" ]]; then
  DIST_DIR="${REPO_ROOT}/dist"
fi

DESKTOP_BIN="${BIN_DIR}/pigcode-desktop"
CLI_BIN="${BIN_DIR}/pigcode"
ICON_SRC="${REPO_ROOT}/apps/desktop/assets/icons/Pigcode.icns"

CEF_APP="${CEF_DIR:?pass --cef-dir with the staged CEF runtime}/Pigcode Browser Engine.app"
for required in "${CEF_APP}/Contents/MacOS/pigcode-cef-engine" "${DESKTOP_BIN}" "${CLI_BIN}" "${ICON_SRC}"; do
  if [[ ! -f "${required}" ]]; then
    echo "package-macos-app.sh: required file missing: ${required}" >&2
    exit 1
  fi
done

# Derive numeric bundle version for Info.plist (e.g. v0.1.0 -> 0.1.0; dry-run -> Cargo.toml version).
RAW_VER="${VERSION#v}"
if [[ "${RAW_VER}" =~ ^[0-9]+\.[0-9]+\.[0-9]+([-.][0-9A-Za-z.]+)?$ ]]; then
  SHORT_VERSION="${RAW_VER}"
else
  SHORT_VERSION="$(python3 - "${REPO_ROOT}/Cargo.toml" <<'PY'
import re, sys
text = open(sys.argv[1], encoding="utf-8").read()
m = re.search(r'(?m)^version\s*=\s*"([^"]+)"', text)
print(m.group(1) if m else "0.1.0")
PY
)"
fi
# CFBundleVersion prefers dot-separated numeric components (strip prerelease suffix if present).
BUNDLE_VERSION="${SHORT_VERSION%%-*}"

mkdir -p "${DIST_DIR}"
DIST_DIR="$(cd "${DIST_DIR}" && pwd)"

STAGE_ROOT="$(mktemp -d "${TMPDIR:-/tmp}/pigcode-macos-pkg.XXXXXX")"
cleanup() {
  rm -rf "${STAGE_ROOT}"
}
trap cleanup EXIT

# 1. Assemble `Pigcode.app` bundle
APP_DIR="${STAGE_ROOT}/Pigcode.app"
mkdir -p "${APP_DIR}/Contents/MacOS" "${APP_DIR}/Contents/Resources"
mkdir -p "${APP_DIR}/Contents/Frameworks"
ditto "${CEF_APP}" "${APP_DIR}/Contents/Frameworks/Pigcode Browser Engine.app"
cp "${CLI_BIN}" "${APP_DIR}/Contents/MacOS/pigcode"
cp "${DESKTOP_BIN}" "${APP_DIR}/Contents/MacOS/pigcode-desktop"
chmod +x "${APP_DIR}/Contents/MacOS/pigcode-desktop"
cp "${ICON_SRC}" "${APP_DIR}/Contents/Resources/Pigcode.icns"

cat > "${APP_DIR}/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleDevelopmentRegion</key>
  <string>en</string>
  <key>CFBundleExecutable</key>
  <string>pigcode-desktop</string>
  <key>CFBundleIdentifier</key>
  <string>dev.pigcode.desktop</string>
  <key>CFBundleInfoDictionaryVersion</key>
  <string>6.0</string>
  <key>CFBundleName</key>
  <string>Pigcode</string>
  <key>CFBundleDisplayName</key>
  <string>Pigcode</string>
  <key>CFBundleIconFile</key>
  <string>Pigcode</string>
  <key>CFBundlePackageType</key>
  <string>APPL</string>
  <key>CFBundleShortVersionString</key>
  <string>${SHORT_VERSION}</string>
  <key>CFBundleVersion</key>
  <string>${BUNDLE_VERSION}</string>
  <key>LSMinimumSystemVersion</key>
  <string>13.0</string>
  <key>NSHighResolutionCapable</key>
  <true/>
  <key>NSHumanReadableCopyright</key>
  <string>Copyright © Pigcode Contributors. MIT License.</string>
</dict>
</plist>
EOF

plutil -lint "${APP_DIR}/Contents/Info.plist"

# 2. Optional macOS Developer ID Signing, DMG & Notarization
DMG_NAME="pigcode-desktop-${VERSION}-${TARGET}.dmg"
DMG_PATH="${DIST_DIR}/${DMG_NAME}"

if [[ -n "${APPLE_SIGNING_IDENTITY:-}" ]]; then
  echo "Signing Pigcode.app with Developer ID identity..."
  codesign --force --options runtime --timestamp \
    --sign "${APPLE_SIGNING_IDENTITY}" \
    "${APP_DIR}/Contents/MacOS/pigcode-desktop"
  codesign --force --options runtime --timestamp --sign "${APPLE_SIGNING_IDENTITY}" "${APP_DIR}/Contents/MacOS/pigcode"
  codesign --force --options runtime --timestamp \
    --sign "${APPLE_SIGNING_IDENTITY}" \
    "${APP_DIR}"
  codesign --verify --deep --strict --verbose=2 "${APP_DIR}"

  echo "Creating ${DMG_NAME}..."
  DMG_STAGE="${STAGE_ROOT}/dmg-root"
  mkdir -p "${DMG_STAGE}"
  ditto "${APP_DIR}" "${DMG_STAGE}/Pigcode.app"
  ln -s /Applications "${DMG_STAGE}/Applications"
  hdiutil create \
    -volname "Pigcode" \
    -srcfolder "${DMG_STAGE}" \
    -ov \
    -format UDZO \
    "${DMG_PATH}"
  codesign --force --timestamp \
    --sign "${APPLE_SIGNING_IDENTITY}" \
    "${DMG_PATH}"

  if [[ -n "${APPLE_NOTARY_KEYCHAIN_PROFILE:-}" || ( -n "${APPLE_ID:-}" && -n "${APPLE_TEAM_ID:-}" && -n "${APPLE_APP_SPECIFIC_PASSWORD:-}" ) ]]; then
    if [[ -n "${APPLE_NOTARY_KEYCHAIN_PROFILE:-}" ]]; then
      echo "Submitting ${DMG_NAME} for Apple notarization (keychain profile)..."
      DMG_NOTARY_JSON="$(xcrun notarytool submit "${DMG_PATH}" \
        --keychain-profile "${APPLE_NOTARY_KEYCHAIN_PROFILE}" \
        --output-format json \
        --wait)"
    else
      echo "Submitting ${DMG_NAME} for Apple notarization (Apple ID)..."
      DMG_NOTARY_JSON="$(xcrun notarytool submit "${DMG_PATH}" \
        --apple-id "${APPLE_ID}" \
        --team-id "${APPLE_TEAM_ID}" \
        --password "${APPLE_APP_SPECIFIC_PASSWORD}" \
        --output-format json \
        --wait)"
    fi
    DMG_NOTARY_STATUS="$(python3 -c 'import json,sys; print(json.loads(sys.argv[1]).get("status",""))' "${DMG_NOTARY_JSON}")"
    if [[ "${DMG_NOTARY_STATUS}" != "Accepted" ]]; then
      echo "Apple notarization failed for ${DMG_NAME}: ${DMG_NOTARY_JSON}" >&2
      exit 1
    fi
    xcrun stapler staple "${DMG_PATH}"
    xcrun stapler staple "${APP_DIR}"
  else
    echo "Notarization credentials not set; skipping xcrun notarytool submission."
  fi
else
  echo "APPLE_SIGNING_IDENTITY not set; skipping codesign, .dmg creation, and notarization."
fi

# 3. Package Desktop .tar.gz archive
DESKTOP_TAR="pigcode-desktop-${VERSION}-${TARGET}.tar.gz"
tar -C "${STAGE_ROOT}" -czf "${DIST_DIR}/${DESKTOP_TAR}" Pigcode.app

# 4. Package Headless Host CLI (`pigcode`) archive
CLI_DIR_NAME="pigcode-cli-${VERSION}-${TARGET}"
CLI_STAGE="${STAGE_ROOT}/${CLI_DIR_NAME}"
mkdir -p "${CLI_STAGE}"
mkdir -p "${CLI_STAGE}/browser-engine"
ditto "${CEF_APP}" "${CLI_STAGE}/browser-engine/Pigcode Browser Engine.app"
cp "${CLI_BIN}" "${CLI_STAGE}/pigcode"
chmod +x "${CLI_STAGE}/pigcode"
if [[ -n "${APPLE_SIGNING_IDENTITY:-}" ]]; then
  codesign --force --options runtime --timestamp \
    --sign "${APPLE_SIGNING_IDENTITY}" \
    "${CLI_STAGE}/pigcode"
  if [[ -n "${APPLE_NOTARY_KEYCHAIN_PROFILE:-}" || ( -n "${APPLE_ID:-}" && -n "${APPLE_TEAM_ID:-}" && -n "${APPLE_APP_SPECIFIC_PASSWORD:-}" ) ]]; then
    CLI_NOTARY_ZIP="${STAGE_ROOT}/${CLI_DIR_NAME}-notary.zip"
    ditto -c -k --keepParent "${CLI_STAGE}" "${CLI_NOTARY_ZIP}"
    if [[ -n "${APPLE_NOTARY_KEYCHAIN_PROFILE:-}" ]]; then
      echo "Submitting ${CLI_DIR_NAME} CLI bundle for Apple notarization (keychain profile)..."
      NOTARY_JSON="$(xcrun notarytool submit "${CLI_NOTARY_ZIP}" \
        --keychain-profile "${APPLE_NOTARY_KEYCHAIN_PROFILE}" \
        --output-format json \
        --wait)"
    else
      echo "Submitting ${CLI_DIR_NAME} CLI bundle for Apple notarization (Apple ID)..."
      NOTARY_JSON="$(xcrun notarytool submit "${CLI_NOTARY_ZIP}" \
        --apple-id "${APPLE_ID}" \
        --team-id "${APPLE_TEAM_ID}" \
        --password "${APPLE_APP_SPECIFIC_PASSWORD}" \
        --output-format json \
        --wait)"
    fi
    NOTARY_STATUS="$(python3 -c 'import json,sys; print(json.loads(sys.argv[1]).get("status",""))' "${NOTARY_JSON}")"
    if [[ "${NOTARY_STATUS}" != "Accepted" ]]; then
      echo "Apple notarization failed for ${CLI_DIR_NAME}: ${NOTARY_JSON}" >&2
      rm -f "${CLI_NOTARY_ZIP}"
      exit 1
    fi
    xcrun stapler staple "${CLI_STAGE}/browser-engine/Pigcode Browser Engine.app"
    rm -f "${CLI_NOTARY_ZIP}"
  fi
fi
if [[ -f "${REPO_ROOT}/LICENSE" ]]; then
  cp "${REPO_ROOT}/LICENSE" "${CLI_STAGE}/"
fi
if [[ -f "${REPO_ROOT}/README.md" ]]; then
  cp "${REPO_ROOT}/README.md" "${CLI_STAGE}/"
fi
CLI_TAR="${CLI_DIR_NAME}.tar.gz"
tar -C "${STAGE_ROOT}" -czf "${DIST_DIR}/${CLI_TAR}" "${CLI_DIR_NAME}"

# 5. Generate & verify per-target SHA256SUMS
SUM_FILE="${DIST_DIR}/SHA256SUMS-${TARGET}.txt"
(
  cd "${DIST_DIR}"
  ARTIFACTS=("${DESKTOP_TAR}" "${CLI_TAR}")
  if [[ -f "${DMG_NAME}" ]]; then
    ARTIFACTS+=("${DMG_NAME}")
  fi
  shasum -a 256 "${ARTIFACTS[@]}" | sort -k2 > "${SUM_FILE}"
  shasum -a 256 -c "${SUM_FILE}"
)

echo "Packaged macOS release artifacts in ${DIST_DIR}:"
ls -lh "${DIST_DIR}"
