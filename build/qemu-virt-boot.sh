#!/bin/bash
# Boot the Pi Agent OS root filesystem on QEMU's generic ARM machine (virt)
# with Debian's arm64 kernel, then smoke-test the agent over SSH.
#
# Why not the emulated Raspberry Pi board: QEMU's raspi3b USB/network
# emulation is fragile (dwc_otg crashes). The virt machine has reliable
# virtio disk/network and a visible console. Everything above the kernel -
# Raspberry Pi OS userland + the agent stage - is exactly the image's.
#
#   FIRST_USER_PASS=... build/qemu-virt-boot.sh <image.img>
set -euo pipefail
IMG="${1:?usage: qemu-virt-boot.sh <image.img>}"
repo="$(cd "$(dirname "$0")/.." && pwd)"
[ -f "$repo/build/local.env" ] && . "$repo/build/local.env"   # this machine's own folders (not in git)
BUILD_DIR="${BUILD_DIR:-$HOME/piagent-build}"
WORK="${QEMU_WORK:-$BUILD_DIR/qemu}"
PASS="${FIRST_USER_PASS:?set FIRST_USER_PASS (see CREDENTIALS.txt in your build folder)}"
mkdir -p "$WORK"
export MSYS_NO_PATHCONV=1

# 1. Debian arm64 kernel + initrd + modules (built once, under arm64 emulation)
if [ ! -s "$WORK/virt/vmlinuz" ]; then
	echo "fetching Debian arm64 kernel..."
	mkdir -p "$WORK/virt"
	docker run --rm --platform linux/arm64 -v "$WORK/virt:/out" debian:trixie bash -euc '
		apt-get update -qq >/dev/null
		DEBIAN_FRONTEND=noninteractive apt-get install -y -qq --no-install-recommends linux-image-arm64 initramfs-tools zstd >/dev/null
		cp /boot/vmlinuz-* /out/vmlinuz; cp /boot/initrd.img-* /out/initrd.img
		tar -C / -cf /out/modules.tar lib/modules'
fi

# 2. test copy of the image: grow root partition, add the kernel's modules
cp -f "$IMG" "$WORK/virt.img"
docker run --rm --privileged -v "$WORK:/work" piagentos-pigen bash -euc '
	cd /work
	truncate -s 16G virt.img
	parted -s virt.img resizepart 2 100%
	start=$(fdisk -l -o Start virt.img | grep -E "^ *[0-9]+ *$" | sed -n 2p | tr -d " ")
	dev=$(losetup -f --show -o $((start*512)) virt.img)
	e2fsck -fy "$dev" >/dev/null 2>&1 || true
	resize2fs "$dev" >/dev/null
	mkdir -p /mnt/r; mount "$dev" /mnt/r
	tar -C /mnt/r -xf virt/modules.tar
	umount /mnt/r; losetup -d "$dev"
	echo "image prepared"'

# 3. boot + checks
docker run --rm -e PASS="$PASS" -v "$WORK:/work" -w /work debian:trixie bash -euo pipefail -c '
apt-get update -qq >/dev/null
DEBIAN_FRONTEND=noninteractive apt-get install -y -qq qemu-system-arm qemu-efi-aarch64 sshpass openssh-client >/dev/null
qemu-system-aarch64 -M virt -cpu cortex-a72 -smp 4 -m 4G \
	-kernel virt/vmlinuz -initrd virt/initrd.img \
	-append "root=/dev/vda2 rootfstype=ext4 rw console=ttyAMA0 fsck.repair=yes" \
	-drive file=virt.img,if=virtio,format=raw \
	-netdev user,id=n0,hostfwd=tcp::2222-:22 -device virtio-net-pci,netdev=n0 \
	-nographic > virt-boot.log 2>&1 &
QPID=$!
ssh_pi() { sshpass -p "$PASS" ssh -p 2222 -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null -o ConnectTimeout=10 -o LogLevel=ERROR pi@127.0.0.1 "$@"; }
echo "booting..."
for i in $(seq 1 120); do
	if ssh_pi true 2>/dev/null; then echo "ssh up after ~$((i*10))s"; break; fi
	kill -0 $QPID 2>/dev/null || { echo "QEMU exited"; tail -60 virt-boot.log; exit 1; }
	sleep 10
done
ssh_pi true || { echo "no ssh"; tail -80 virt-boot.log; exit 1; }
# give the agent services and the desktop a moment after login is possible
ssh_pi "for i in \$(seq 1 60); do systemctl is-active -q piagent-broker && break; sleep 5; done; sleep 20" || true

fail=0
# SUDO in a check = sudo fed the pi password (pi has no passwordless sudo)
check() { local c="${2//SUDO /echo $PASS | sudo -S -p \"\" }"; if ssh_pi "$c" >/tmp/out 2>&1; then echo "PASS  $1"; else echo "FAIL  $1"; sed "s/^/      /" /tmp/out | tail -15; fail=1; fi; }
check "broker service active"              "systemctl is-active piagent-broker"
check "brain service active"               "systemctl is-active piagent-brain"
check "agent desktop service active"       "systemctl is-active piagent-desktop"
check "agent user groups (no agentctl/input)" "id agent; ! id -nG agent | grep -qwE \"agentctl|input\""
check "broker socket root:agentsock 660"   "stat -c %U:%G:%a /run/piagent/broker.sock | grep -qx root:agentsock:660"
check "browser runs as its own user"         "ps -o user= -C chromium | sort -u | grep -qx agentweb && ! ps -o user= -C chromium | grep -qx agent"
check "agent cannot read the browser profile" "SUDO -u agent ls /var/lib/agentweb 2>&1 | grep -q \"Permission denied\""
check "agent cannot reach the browser control port" "! SUDO -u agent curl -sS -m 5 http://127.0.0.1:9222/json/version"
check "agent cannot see the browser screen"     "! SUDO -u agent bash -c \"exec 3<>/dev/tcp/127.0.0.1/5902\""
check "broker (root) reaches the browser screen" "SUDO bash -c \"exec 3<>/dev/tcp/127.0.0.1/5902; head -c 3 <&3\" | grep -q RFB"
check "broker (root) reaches the control port"  "SUDO curl -fsS -m 10 http://127.0.0.1:9222/json/version | grep -q Browser"
check "web token unreadable for agent"     "SUDO -u agent cat /var/lib/piagent/web.token 2>&1 | grep -q \"Permission denied\""
check "keys unreadable for agent"          "SUDO -u agent cat /etc/piagent/keys.env 2>&1 | grep -q \"Permission denied\""
check "agent CLI talks to broker"          "agent status | grep -q autonomy"
check "D-Bus service answers"              "busctl call org.piagent.Agent1 /org/piagent/Agent1 org.piagent.Agent1 Status | grep -q version"
check "chat UI served"                     "curl -fsS http://127.0.0.1:47800/ | grep -qi \"<html\""
check "MCP rejects missing token"          "test \$(curl -s -o /dev/null -w %{http_code} -X POST -H content-type:application/json http://127.0.0.1:47800/mcp -d {}) = 401"
check "agent desktop is a Wayland session" "SUDO ls /run/user/\$(id -u agent)/ | grep -q wayland-"
check "agent screen over VNC (5901) + noVNC (6080)" "ss -ltn | grep -q 127.0.0.1:5901 && ss -ltn | grep -q 127.0.0.1:6080"
check "task flows CLI->broker->brain (no key yet: clear error)" "timeout 120 agent \"hello\" 2>&1 | tee /dev/stderr | grep -q keys.env"
check "a11y tree of the agent desktop"     "u=\$(id -u agent); SUDO -u agent env XDG_RUNTIME_DIR=/run/user/\$u DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/\$u/bus python3 /usr/lib/piagent/a11y.py \"{\\\"op\\\":\\\"tree\\\",\\\"max\\\":20}\" | python3 -c \"import json,sys; print(len(json.load(sys.stdin)), chr(110)+chr(111)+chr(100)+chr(101)+chr(115))\""
check "agent can make a PDF"                  "echo eyJ0aXRsZSI6IlQiLCJtYXJrZG93biI6ImhpIn0= | base64 -d > /tmp/j; chmod 644 /tmp/j; SUDO -u agent sh -c \"python3 /usr/lib/piagent/document.py pdf /home/agent/work/t.pdf < /tmp/j\" | grep -q true"
check "engine runner starts"                  "SUDO -u agent sh -c \"node /usr/lib/piagent/engine.mjs nope < /dev/null\" | grep -q usage"
check "Super+Space summon bound in labwc"  "grep -rq agent-summon /etc/xdg/labwc"
echo "--- service logs"
ssh_pi "echo $PASS | sudo -S -p \"\" journalctl -u piagent-broker -u piagent-brain -u piagent-desktop -b --no-pager | tail -40" || true
ssh_pi "echo $PASS | sudo -S -p \"\" poweroff" >/dev/null 2>&1 || true
sleep 5; kill $QPID 2>/dev/null || true
exit $fail
'
