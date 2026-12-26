#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PKG_DIR="$(cd "${SCRIPT_DIR}/../DriveVFS" && pwd)"
OUT_DIR="${1:-${SCRIPT_DIR}/../dist}"
APP_DIR="${OUT_DIR}/DriveVFS.app"

echo "Building DriveVFS (release)..."
swift build --package-path "${PKG_DIR}" -c release

BIN_PATH="$(swift build --package-path "${PKG_DIR}" -c release --show-bin-path)/DriveVFS"

echo "Bundling ${APP_DIR}..."
rm -rf "${APP_DIR}"
mkdir -p "${APP_DIR}/Contents/MacOS" "${APP_DIR}/Contents/Resources"
cp "${BIN_PATH}" "${APP_DIR}/Contents/MacOS/DriveVFS"
cp "${PKG_DIR}/Info.plist" "${APP_DIR}/Contents/Info.plist"
chmod +x "${APP_DIR}/Contents/MacOS/DriveVFS"

echo "Done: ${APP_DIR}"
