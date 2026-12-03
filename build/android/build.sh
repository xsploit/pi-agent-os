#!/bin/bash
# Build the Android app in Docker (WSL). Output and the signing key stay in ~/piagent-build\android.
#   APP_URL=https://NAME.TAILNET.ts.net APP_VERSION=1 build/android/build.sh
set -euo pipefail
cd "$(dirname "$0")"
OUT=${OUT:-~/piagent-build/android}
mkdir -p "$OUT"
docker build -q -t piagent-android . >/dev/null
docker run --rm -e APP_URL -e APP_VERSION -v "$OUT:/out" -v piagent-gradle:/root/.gradle piagent-android
