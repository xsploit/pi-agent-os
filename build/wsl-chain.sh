#!/bin/bash
# The whole chain (binary, e2e, image, VM boot test) inside a WSL/Linux system with its own
# Docker engine, so nothing large lands on a Windows drive until the finished image is copied out.
#   wsl -d piagent -u root -- bash /mnt/c/.../pi-agent-os/build/wsl-chain.sh
set -euo pipefail
SRC="${SRC:-$(cd "$(dirname "$0")/.." && pwd)}"
[ -f "$SRC/build/local.env" ] && . "$SRC/build/local.env"   # this machine's own folders (not in git)
BUILD_DIR="${BUILD_DIR:-$HOME/piagent-build}"
DEST="${DEST:-$BUILD_DIR}"
REPO=/root/pi-agent-os
export OUT=/root/piagent-build QEMU_WORK=/root/qemu-test
git config --global --get-all safe.directory | grep -qx '\*' || git config --global --add safe.directory '*'
[ -d "$REPO" ] || git clone -q "$SRC" "$REPO"
git -C "$REPO" fetch -q "$SRC" HEAD && git -C "$REPO" reset -q --hard FETCH_HEAD
echo "building $(git -C "$REPO" log --oneline -1)"
# the same pi-gen commit as the Windows checkout
pigen="$REPO/upstream/pi-gen-arm64"
[ -f "$pigen/build.sh" ] || { mkdir -p "$REPO/upstream"; git clone -q "$SRC/upstream/pi-gen-arm64" "$pigen"; }
mkdir -p "$OUT" "$QEMU_WORK"; cd "$REPO"
FIRST_USER_PASS="$(sed -n 's/^password: //p' "$DEST/CREDENTIALS.txt" | tr -d '\r')"; export FIRST_USER_PASS
hide() { sed "s/$FIRST_USER_PASS/<pw>/g" "$1" | tail -20; }

rm -rf build/out
bash build/build-agentd.sh all > /root/build.log 2>&1 || { echo BUILD FAILED; hide /root/build.log; exit 1; }
echo "build ok"
bash tests/e2e/run.sh > /root/e2e.log 2>&1 && r=0 || r=$?
echo "e2e exit $r, $(grep -c '^PASS ' /root/e2e.log) passed"; [ $r = 0 ] || { grep -E '^FAIL|Failure' /root/e2e.log; hide /root/e2e.log; exit 1; }
bash build/build-image-docker.sh > /root/image.log 2>&1 && r=0 || r=$?
echo "image exit $r"; [ $r = 0 ] || { hide /root/image.log; exit 1; }
img="$(ls -t "$OUT"/deploy/*.img | head -1)"
bash build/qemu-virt-boot.sh "$img" > /root/vmtest.log 2>&1 && r=0 || r=$?
echo "vm exit $r"; grep -E '^(PASS|FAIL)|^ {6}|QEMU exited|no ssh' /root/vmtest.log | cut -c1-200 || true
rm -f "$QEMU_WORK/virt.img"
[ $r = 0 ] || { hide /root/vmtest.log; exit 1; }
# only a tested image replaces the one on the Windows drive; the new copy is complete first
mkdir -p "$DEST/deploy.new"; cp "$OUT"/deploy/* "$DEST/deploy.new/"
cmp "$img" "$DEST/deploy.new/$(basename "$img")"
rm -rf "$DEST/deploy"; mv "$DEST/deploy.new" "$DEST/deploy"; rm -rf "$OUT/deploy"
ls -la "$DEST/deploy"
(cd "$DEST/deploy" && sha256sum ./*.img)
