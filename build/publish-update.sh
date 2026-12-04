#!/bin/bash
# Sign an update and drop it on the Pi over SSH; the Pi installs it by itself within two minutes.
#   build/publish-update.sh [agentd binary]     (Git Bash on the PC; KEY = private signing key)
set -euo pipefail
cd "$(dirname "$0")/.."
[ -f "./build/local.env" ] && . "./build/local.env"   # this machine's own folders (not in git)
BUILD_DIR="${BUILD_DIR:-$HOME/piagent-build}"
KEY="${KEY:-$BUILD_DIR/update-key.pem}"; HOST="${HOST:-piagent}"; BIN="${1:-build/out/aarch64/agentd}"
T="$(mktemp -d)"; trap 'rm -rf "$T"' EXIT; mkdir "$T/files"
date +%s > "$T/VERSION"
cp "$BIN" "$T/files/agentd"
for f in a11y.py agent-browser.sh agent-desktop.sh document.py engine.mjs firstboot.sh update.sh wifi-check.sh screen-idle.sh; do tr -d '\r' < "os/stage-agent/files/$f" > "$T/files/$f"; done
tar -C "$T" -cf "$T/u.tar" VERSION files
openssl pkeyutl -sign -inkey "$KEY" -rawin -in "$T/u.tar" -out "$T/u.tar.sig"
n="update-$(cat "$T/VERSION")"
scp -q -o BatchMode=yes "$T/u.tar" "$HOST:/var/lib/piagent-updates/$n.part"
scp -q -o BatchMode=yes "$T/u.tar.sig" "$HOST:/var/lib/piagent-updates/$n.tar.sig"
ssh -o BatchMode=yes "$HOST" "mv /var/lib/piagent-updates/$n.part /var/lib/piagent-updates/$n.tar"
echo "sent $n"
