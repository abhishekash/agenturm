#!/usr/bin/env bash
set -euo pipefail

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
SCRATCH="${AGENTURM_STATUS_BUILD_DIR:-${ROOT}/.build}"

swift --version
sw_vers
swift test --package-path "$ROOT" --scratch-path "$SCRATCH"
