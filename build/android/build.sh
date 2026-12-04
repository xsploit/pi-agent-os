#!/bin/bash
# Build the Android app in Docker (WSL). Output and the signing key stay in $BUILD_DIR/android (default ~/piagent-build/android).
#   APP_URL=https://NAME.TAILNET.ts.net APP_VERSION=1 build/android/build.sh
set -euo pipefail
cd "$(dirname "$0")"
[ -f "../../build/local.env" ] && . "../../build/local.env"   # this machine's own folders (not in git)
BUILD_DIR="${BUILD_DIR:-$HOME/piagent-build}"
OUT=${OUT:-$BUILD_DIR/android}
mkdir -p "$OUT"
docker build -q -t piagent-android . >/dev/null
docker run --rm -e APP_URL -e APP_VERSION -v "$OUT:/out" -v piagent-gradle:/root/.gradle piagent-android
