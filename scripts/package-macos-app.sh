#!/usr/bin/env bash
set -euo pipefail

# Assemble Burnstick.app from compiled burnstick-gui and burnstick binaries plus favicon.png.
# Usage: scripts/package-macos-app.sh <gui_bin> <cli_bin> <out_app_dir> [version]

if [ "$#" -lt 3 ] || [ "$#" -gt 4 ]; then
  echo "Usage: $0 <gui_bin> <cli_bin> <out_app_dir> [version]" >&2
  exit 2
fi

GUI_BIN="$1"
CLI_BIN="$2"
APP_DIR="$3"
VERSION="${4:-0.4.0}"
BUNDLE_VERSION="${VERSION%%-*}"

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
FAVICON="${REPO_ROOT}/favicon.png"

if [ ! -f "${GUI_BIN}" ]; then
  echo "ERROR: GUI binary not found: ${GUI_BIN}" >&2
  exit 1
fi
if [ ! -f "${CLI_BIN}" ]; then
  echo "ERROR: CLI binary not found: ${CLI_BIN}" >&2
  exit 1
fi
if [ ! -f "${FAVICON}" ]; then
  echo "ERROR: favicon.png not found: ${FAVICON}" >&2
  exit 1
fi

rm -rf "${APP_DIR}"
mkdir -p "${APP_DIR}/Contents/MacOS" "${APP_DIR}/Contents/Resources"

cp "${GUI_BIN}" "${APP_DIR}/Contents/MacOS/burnstick-gui"
cp "${CLI_BIN}" "${APP_DIR}/Contents/MacOS/burnstick"
chmod 755 "${APP_DIR}/Contents/MacOS/burnstick-gui" "${APP_DIR}/Contents/MacOS/burnstick"

cat > "${APP_DIR}/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleDevelopmentRegion</key>
  <string>en</string>
  <key>CFBundleDisplayName</key>
  <string>Burnstick</string>
  <key>CFBundleExecutable</key>
  <string>burnstick-gui</string>
  <key>CFBundleIconFile</key>
  <string>AppIcon</string>
  <key>CFBundleIdentifier</key>
  <string>dev.dynacom.burnstick</string>
  <key>CFBundleInfoDictionaryVersion</key>
  <string>6.0</string>
  <key>CFBundleName</key>
  <string>Burnstick</string>
  <key>CFBundlePackageType</key>
  <string>APPL</string>
  <key>CFBundleShortVersionString</key>
  <string>${VERSION}</string>
  <key>CFBundleVersion</key>
  <string>${BUNDLE_VERSION}</string>
  <key>LSApplicationCategoryType</key>
  <string>public.app-category.utilities</string>
  <key>LSMinimumSystemVersion</key>
  <string>12.0</string>
  <key>NSHighResolutionCapable</key>
  <true/>
  <key>NSRemovableVolumesUsageDescription</key>
  <string>Burnstick needs access to removable USB drives to flash bootable images, reconfigure partitions, and read BURNLOG reports.</string>
  <key>NSSupportsAutomaticGraphicsSwitching</key>
  <true/>
</dict>
</plist>
PLIST

if [ "$(uname -s)" = "Darwin" ] && command -v sips >/dev/null 2>&1 && command -v iconutil >/dev/null 2>&1; then
  TMP_ICONSET="$(mktemp -d)/AppIcon.iconset"
  mkdir -p "${TMP_ICONSET}"
  trap 'rm -rf "$(dirname "${TMP_ICONSET}")"' EXIT

  sips -z 16 16     "${FAVICON}" --out "${TMP_ICONSET}/icon_16x16.png" >/dev/null
  sips -z 32 32     "${FAVICON}" --out "${TMP_ICONSET}/icon_16x16@2x.png" >/dev/null
  sips -z 32 32     "${FAVICON}" --out "${TMP_ICONSET}/icon_32x32.png" >/dev/null
  sips -z 64 64     "${FAVICON}" --out "${TMP_ICONSET}/icon_32x32@2x.png" >/dev/null
  sips -z 128 128   "${FAVICON}" --out "${TMP_ICONSET}/icon_128x128.png" >/dev/null
  sips -z 256 256   "${FAVICON}" --out "${TMP_ICONSET}/icon_128x128@2x.png" >/dev/null
  sips -z 256 256   "${FAVICON}" --out "${TMP_ICONSET}/icon_256x256.png" >/dev/null
  sips -z 512 512   "${FAVICON}" --out "${TMP_ICONSET}/icon_256x256@2x.png" >/dev/null
  sips -z 512 512   "${FAVICON}" --out "${TMP_ICONSET}/icon_512x512.png" >/dev/null
  sips -z 1024 1024 "${FAVICON}" --out "${TMP_ICONSET}/icon_512x512@2x.png" >/dev/null

  iconutil -c icns "${TMP_ICONSET}" -o "${APP_DIR}/Contents/Resources/AppIcon.icns"
elif command -v python3 >/dev/null 2>&1 && [ -f "${REPO_ROOT}/scripts/make-icns.py" ]; then
  python3 "${REPO_ROOT}/scripts/make-icns.py" "${FAVICON}" "${APP_DIR}/Contents/Resources/AppIcon.icns"
else
  echo "WARNING: sips/iconutil and make-icns.py unavailable; copying favicon.png as fallback resource." >&2
  cp "${FAVICON}" "${APP_DIR}/Contents/Resources/favicon.png"
fi

echo "Packaged ${APP_DIR} (version ${VERSION})."
