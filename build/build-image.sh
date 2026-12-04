#!/bin/bash -e
set -euo pipefail

repo="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd -P)"
[ -f "$repo/build/local.env" ] && . "$repo/build/local.env"   # this machine's own folders (not in git)
BUILD_DIR="${BUILD_DIR:-$HOME/piagent-build}"
workspace="$(realpath -m -- "${WORK_DIR:-$BUILD_DIR}")"
pigen="${workspace}/pi-gen"
source_tree="${repo}/upstream/pi-gen"
stage="${repo}/os/stage-agent"
agentd="${repo}/build/out/aarch64/agentd"

# pi-gen's Docker wrapper sources the config path without shell quoting.
if [[ "${workspace}" =~ [[:space:]] ]]; then
	echo "build-image: use a WORK_DIR without whitespace." >&2
	exit 1
fi
if [ ! -f "${source_tree}/build-docker.sh" ]; then
	echo "build-image: missing upstream/pi-gen checkout." >&2
	exit 1
fi
if [ "$(realpath -m -- "${pigen}")" = "$(realpath -- "${source_tree}")" ] || [ -L "${pigen}" ]; then
	echo "build-image: WORK_DIR/pi-gen must be a separate writable copy." >&2
	exit 1
fi

mkdir -p -- "${workspace}"
if ! grep -q '^export ARCH=arm64$' "${source_tree}/build.sh"; then
	# The supplied master checkout targets armhf. Keep an arm64 checkout
	# beside the build copy to resume with the same pi-gen revision.
	source_tree="${workspace}/pi-gen-arm64"
	if [ ! -d "${source_tree}/.git" ]; then
		git clone --depth 1 --single-branch --branch arm64 \
			https://github.com/RPi-Distro/pi-gen.git "${source_tree}"
	fi
fi
if ! grep -q '^export ARCH=arm64$' "${source_tree}/build.sh"; then
	echo "build-image: expected an arm64 pi-gen source tree at ${source_tree}." >&2
	exit 1
fi

if [ ! -s "${agentd}" ]; then
	(cd "${repo}" && bash build/build-agentd.sh aarch64)
fi
if ! LC_ALL=C readelf -h "${agentd}" | grep -q 'Machine:.*AArch64'; then
	echo "build-image: expected an AArch64 ELF at ${agentd}." >&2
	exit 1
fi
install -m0755 "${agentd}" "${stage}/files/agentd"
mkdir -p -- "${pigen}/stage-agent"
rsync -a --exclude='/.git' "${source_tree}/" "${pigen}/"
rsync -a "${stage}/" "${pigen}/stage-agent/"
# official images trust the publisher's update key; your own builds can trust yours (UPDATE_PUB=file)
[ -z "${UPDATE_PUB:-}" ] || cp -- "${UPDATE_PUB}" "${pigen}/stage-agent/files/update.pub"
touch "${pigen}/stage2/SKIP_IMAGES" "${pigen}/stage4/SKIP_IMAGES"

password="${FIRST_USER_PASS:-}"
if [ -z "${password}" ] && [ -t 0 ]; then
	read -r -s -p 'Password for the pi account: ' password
	printf '\n' >&2
fi
if [ -z "${password}" ] || [[ "${password}" == *$'\r'* || "${password}" == *$'\n'* ]]; then
	echo "build-image: set FIRST_USER_PASS to a nonempty, single-line password." >&2
	exit 1
fi
# pi-gen interpolates this value into a double-quoted chroot heredoc command.
password="$(printf '%s' "${password}" | sed 's/[\\"$`]/\\&/g')"
unset FIRST_USER_PASS

# Keep the password-bearing config outside the Docker build context.
config="$(mktemp "${workspace}/pi-gen.config.XXXXXXXX")"
trap 'rm -f -- "${config}"' EXIT
{
	printf '%s\n' 'IMG_NAME=piagentos' 'ARCHIVE_FILENAME=piagentos' 'DEPLOY_COMPRESSION=xz' \
		'RELEASE=trixie' 'ENABLE_SSH=1' \
		'DISABLE_FIRST_BOOT_USER_RENAME=1' 'STAGE_LIST="stage0 stage1 stage2 stage3 stage4 stage-agent"'
	printf 'TARGET_HOSTNAME=%q\n' "${PI_HOSTNAME:-piagent}"
	printf 'FIRST_USER_NAME=%q\n' "${PI_USER:-pi}"
	printf 'FIRST_USER_PASS=%q\n' "${password}"
	printf 'LOCALE_DEFAULT=%q\n' "${LOCALE_DEFAULT:-en_US.UTF-8}"
	printf 'KEYBOARD_KEYMAP=%q\n' "${KEYBOARD_KEYMAP:-us}"
	printf 'KEYBOARD_LAYOUT=%q\n' "${KEYBOARD_LAYOUT:-English (US)}"
	printf 'TIMEZONE_DEFAULT=%q\n' "${TIMEZONE_DEFAULT:-Etc/UTC}"
} > "${config}"
unset password

export CONTINUE="${CONTINUE:-0}"
export CONTAINER_NAME="${CONTAINER_NAME:-piagentos_pigen_work}"
export GIT_HASH
GIT_HASH="$(git -C "${source_tree}" rev-parse HEAD)"
# WORK_DIR is the host workspace above. pi-gen keeps its rootfs in Docker.
unset WORK_DIR
cd "${pigen}"
./build-docker.sh -c "${config}"

image="${pigen}/deploy/piagentos-agent.img.xz"
if [ ! -s "${image}" ]; then
	echo "build-image: expected exported image at ${image}." >&2
	exit 1
fi
printf 'Pi Agent OS image: %s\n' "${image}"
