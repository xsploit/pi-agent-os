#!/bin/bash
# Build the Tuse image with only Docker (works from Git Bash on Windows
# or from Linux). Same steps as pi-gen's build-docker.sh, without needing a
# Linux host path for the config: the rootfs lives in a Docker volume, the
# finished image is copied to $OUT.
#
#   FIRST_USER_PASS=... build/build-image-docker.sh      (password optional: generated if unset)
#   CONTINUE=1 build/build-image-docker.sh               (resume after a failure)
set -euo pipefail

repo="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
[ -f "$repo/build/local.env" ] && . "$repo/build/local.env"   # this machine's own folders (not in git)
BUILD_DIR="${BUILD_DIR:-$HOME/piagent-build}"
OUT="${OUT:-$BUILD_DIR}"
PI_USER="${PI_USER:-pi}"; PI_HOSTNAME="${PI_HOSTNAME:-piagent}"
ctx="$OUT/pi-gen"
src="$repo/upstream/pi-gen-arm64"
agentd="$repo/build/out/aarch64/agentd"
vol="piagentos-pigen-work"

[ -f "$src/build.sh" ] || git -c core.autocrlf=false clone -q --depth 1 --branch arm64 https://github.com/RPi-Distro/pi-gen.git "$src"
git_hash="$(git -C "$src" rev-parse HEAD)"
[ -s "$agentd" ] || bash "$repo/build/build-agentd.sh" aarch64
file "$agentd" | grep -q aarch64 || { echo "not an aarch64 binary: $agentd" >&2; exit 1; }

# 1. assemble the build context: upstream pi-gen + our stage + the binary
rm -rf "$ctx"; mkdir -p "$ctx"
(cd "$src" && tar --exclude=.git -cf - .) | (cd "$ctx" && tar -xf -)
cp -r "$repo/os/stage-agent" "$ctx/stage-agent"
cp "$agentd" "$ctx/stage-agent/files/agentd"
# official images trust the publisher's update key; your own builds can trust yours (UPDATE_PUB=file)
[ -z "${UPDATE_PUB:-}" ] || cp "$UPDATE_PUB" "$ctx/stage-agent/files/update.pub"
touch "$ctx/stage2/SKIP_IMAGES" "$ctx/stage4/SKIP_IMAGES"

# 2. config (password passed at run time, never written into the image layer)
pass="${FIRST_USER_PASS:-}"
if [ -z "$pass" ]; then
	pass="$(head -c 18 /dev/urandom | base64 | tr -dc 'A-Za-z0-9' | head -c 16)"
	# readable by this user only, also when the file already existed with looser rights
	mkdir -p "$OUT"; (umask 077; tmp="$(mktemp "$OUT/.cred.XXXXXX")"; printf 'Tuse image\nuser: %s\npassword: %s\n' "$PI_USER" "$pass" > "$tmp"; mv -f "$tmp" "$OUT/CREDENTIALS.txt")
	echo "generated a password for user $PI_USER -> $OUT/CREDENTIALS.txt"
fi
case "$pass" in *$'\n'*|*$'\r'*) echo "FIRST_USER_PASS must be one line" >&2; exit 1;; esac
# pi-gen puts the password into a second, double-quoted shell command in the chroot: escape it for that one too
pass="$(printf '%s' "$pass" | sed 's/[\\"$`]/\\&/g')"
cat > "$ctx/config" <<EOF
IMG_NAME=piagentos
ARCHIVE_FILENAME=piagentos
DEPLOY_COMPRESSION=none
RELEASE=trixie
TARGET_HOSTNAME=$PI_HOSTNAME
FIRST_USER_NAME=$PI_USER
ENABLE_SSH=1
DISABLE_FIRST_BOOT_USER_RENAME=1
LOCALE_DEFAULT=${LOCALE_DEFAULT:-en_US.UTF-8}
KEYBOARD_KEYMAP=${KEYBOARD_KEYMAP:-us}
KEYBOARD_LAYOUT="${KEYBOARD_LAYOUT:-English (US)}"
TIMEZONE_DEFAULT=${TIMEZONE_DEFAULT:-Etc/UTC}
STAGE_LIST="stage0 stage1 stage2 stage3 stage4 stage-agent"
EOF
# pi-gen scripts must keep LF endings even when the repo was checked out on Windows
find "$ctx" -type f ! -name agentd -print0 | { xargs -0 grep -IlZ $'\r' 2>/dev/null || true; } | xargs -0 -r sed -i 's/\r$//'

# 3. builder image (same Dockerfile pi-gen uses, trixie base)
docker build -q --build-arg BASE_IMAGE=debian:trixie -t piagentos-pigen "$ctx" >/dev/null

# 4. build inside a privileged container; rootfs in a named volume
# the old container first: while it exists it holds the work volume, and a fresh build must not reuse it
docker rm -fv piagentos-build >/dev/null 2>&1 || true
if [ "${CONTINUE:-0}" != 1 ] && docker volume inspect "$vol" >/dev/null 2>&1; then
	docker volume rm "$vol" >/dev/null || { echo "could not remove the old build volume $vol; remove it (docker volume rm $vol) or set CONTINUE=1" >&2; exit 1; }
fi
docker run --name piagentos-build --privileged -e "FIRST_USER_PASS=$pass" -e "CONTINUE=${CONTINUE:-0}" -e "GIT_HASH=$git_hash" \
	-v "$vol:/pi-gen/work" piagentos-pigen bash -e -o pipefail -c '
	dpkg-reconfigure qemu-user-binfmt >/dev/null 2>&1 || true
	mount -t binfmt_misc binfmt_misc /proc/sys/fs/binfmt_misc 2>/dev/null || true
	if [ "$(uname -m)" != aarch64 ] && ! [ -e /proc/sys/fs/binfmt_misc/qemu-aarch64 ]; then
		[ ! -e /proc/sys/fs/binfmt_misc/qemu-aarch64-rpi ] || echo -1 > /proc/sys/fs/binfmt_misc/qemu-aarch64-rpi
		echo ":qemu-aarch64-rpi:M::\x7fELF\x02\x01\x01\x00\x00\x00\x00\x00\x00\x00\x00\x00\x02\x00\xb7\x00:\xff\xff\xff\xff\xff\xff\xff\x00\xff\xff\xff\xff\xff\xff\xff\xff\xfe\xff\xff\xff:/usr/bin/qemu-aarch64:F" > /proc/sys/fs/binfmt_misc/register
	fi
	cd /pi-gen
	printf "FIRST_USER_PASS=%q\n" "$FIRST_USER_PASS" >> config
	./build.sh -c config
	cp work/*/build.log deploy/ 2>/dev/null || true
'
rm -rf "$OUT/deploy"; mkdir -p "$OUT/deploy"
docker cp piagentos-build:/pi-gen/deploy/. "$OUT/deploy/"
docker rm -v piagentos-build >/dev/null # -v: the image copy in its unnamed volume is 7 GB
docker volume rm "$vol" >/dev/null
rm -f "$ctx/config"
ls -la "$OUT/deploy"
