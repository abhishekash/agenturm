#!/usr/bin/env bash
set -euo pipefail

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
SCRATCH="${AGENTURM_STATUS_BUILD_DIR:-${ROOT}/.build}"
BUILD_DIR="${ROOT}/build"
APP="${BUILD_DIR}/AgenturmStatus.app"

swift --version
sw_vers

swift build \
  --package-path "$ROOT" \
  --scratch-path "$SCRATCH" \
  -c release \
  --product AgenturmStatus

BIN_DIR=$(swift build --package-path "$ROOT" --scratch-path "$SCRATCH" -c release --show-bin-path)
BIN="${BIN_DIR}/AgenturmStatus"
[[ -x "$BIN" ]]

rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp "$BIN" "$APP/Contents/MacOS/AgenturmStatus"
cp "$ROOT/Resources/Info.plist" "$APP/Contents/Info.plist"
chmod 755 "$APP/Contents/MacOS/AgenturmStatus"
plutil -lint "$APP/Contents/Info.plist"

# Credential-free local signing: ad-hoc only. No developer team, certificate,
# Apple ID, provisioning profile or notarization is configured or requested.
if grep -q 'DEVELOPMENT_TEAM\|TeamIdentifier' "$APP/Contents/Info.plist"; then
  echo "Unexpected developer team configuration in Info.plist" >&2
  exit 1
fi
codesign --force --sign - --timestamp=none "$APP"
codesign --verify --deep --strict --verbose=2 "$APP"
codesign -dv --verbose=4 "$APP" 2>&1 | tee "$BUILD_DIR/codesign-info.txt"
grep -q 'Signature=adhoc' "$BUILD_DIR/codesign-info.txt"
grep -q 'TeamIdentifier=not set' "$BUILD_DIR/codesign-info.txt"

find "$APP" -maxdepth 4 -print
echo "Built ad-hoc signed ${APP} without a developer team"
