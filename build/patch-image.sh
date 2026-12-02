#!/bin/bash
# Patch a built image in place with the current agentd binary and stage files
# (units, config templates, helpers) - for quick iteration without a full
# pi-gen rebuild. The real build reproduces the same result from os/stage-agent.
#   build/patch-image.sh <image.img>
set -euo pipefail
IMG="${1:?usage: patch-image.sh <image.img>}"
repo="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
dir="$(cd "$(dirname "$IMG")" && pwd)"; name="$(basename "$IMG")"
export MSYS_NO_PATHCONV=1
docker run --rm --privileged -v "$dir:/img" -v "$repo:/repo:ro" piagentos-pigen bash -euc "
	losetup -a | grep -F '$name' | cut -d: -f1 | xargs -r -n1 losetup -d
	start=\$(fdisk -l -o Start '/img/$name' | grep -E '^ *[0-9]+ *\$' | sed -n 2p | tr -d ' ')
	mkdir -p /mnt/r; mount -o loop,offset=\$((start*512)) '/img/$name' /mnt/r
	install -m0755 /repo/build/out/aarch64/agentd /mnt/r/usr/bin/agentd
	for u in /repo/os/stage-agent/files/*.service; do install -m0644 \"\$u\" /mnt/r/etc/systemd/system/; done
	install -m0755 /repo/os/stage-agent/files/a11y.py /mnt/r/usr/lib/piagent/a11y.py
	install -m0755 /repo/os/stage-agent/files/agent-desktop.sh /mnt/r/usr/lib/piagent/agent-desktop.sh; sed -i "s/\r$//" /mnt/r/usr/lib/piagent/agent-desktop.sh
	sed -i 's/\r\$//' /mnt/r/etc/systemd/system/piagent-*.service
	grep -H 'After=\|Condition' /mnt/r/etc/systemd/system/piagent-broker.service /mnt/r/etc/systemd/system/piagent-ollama.service
	umount /mnt/r"
echo patched "$IMG"
