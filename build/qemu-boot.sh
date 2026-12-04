#!/bin/bash
# Boot a built Pi Agent OS image in QEMU (emulated Raspberry Pi 3B, aarch64)
# inside Docker, then smoke-test the agent services over SSH.
#
#   build/qemu-boot.sh <image.img> [--interactive]
#
# Needs only Docker. Uses a COPY of the image (the original stays untouched).
# Default credentials come from the image build (FIRST_USER_PASS).
# SSH is forwarded to localhost:2222.
set -euo pipefail

IMG="${1:?usage: qemu-boot.sh <image.img> [--interactive]}"
MODE="${2:-smoke}"
repo="$(cd "$(dirname "$0")/.." && pwd)"
[ -f "$repo/build/local.env" ] && . "$repo/build/local.env"   # this machine's own folders (not in git)
BUILD_DIR="${BUILD_DIR:-$HOME/piagent-build}"
WORK="${QEMU_WORK:-$BUILD_DIR/qemu}"
PASS="${FIRST_USER_PASS:-raspberry}"
mkdir -p "$WORK"
cp -f "$IMG" "$WORK/sd.img"

MSYS_NO_PATHCONV=1 docker run --rm ${MODE:+-i} $( [ "$MODE" = "--interactive" ] && echo -t ) \
  -e PASS="$PASS" -e MODE="$MODE" -p 2222:2222 \
  -v "$WORK:/work" -w /work debian:trixie bash -euo pipefail -c '
apt-get update -qq >/dev/null
DEBIAN_FRONTEND=noninteractive apt-get install -y -qq qemu-system-arm qemu-utils mtools fdisk sshpass openssh-client >/dev/null

# SD card size must be a power of two for the raspi machine
qemu-img resize -f raw sd.img 16G >/dev/null

# pull kernel + device tree out of the FAT boot partition (no loop devices needed)
start=$(fdisk -l -o Start sd.img | awk "/^ *[0-9]+ *\$/ {print \$1; exit}")
off=$((start * 512))
mcopy -o -i "sd.img@@$off" ::kernel8.img ::bcm2710-rpi-3-b-plus.dtb .

QEMU=(qemu-system-aarch64 -M raspi3b -cpu cortex-a53 -m 1G -smp 4
  -kernel kernel8.img -dtb bcm2710-rpi-3-b-plus.dtb
  -drive file=sd.img,format=raw,if=sd
  -append "rw earlycon=pl011,0x3f201000 console=ttyAMA0,115200 root=/dev/mmcblk0p2 rootfstype=ext4 rootwait fsck.repair=yes dwc_otg.fiq_fsm_enable=0"
  -usb -device usb-net,netdev=net0 -netdev user,id=net0,hostfwd=tcp::2222-:22
  -nographic)

if [ "$MODE" = "--interactive" ]; then exec "${QEMU[@]}"; fi

"${QEMU[@]}" > boot.log 2>&1 &
QPID=$!
ssh_pi() { sshpass -p "$PASS" ssh -p 2222 -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null -o ConnectTimeout=10 pi@127.0.0.1 "$@"; }
echo "booting (emulation is slow; first boot can take 10+ minutes)..."
for i in $(seq 1 180); do
  if ssh_pi true 2>/dev/null; then echo "ssh up after ~$((i*10))s"; break; fi
  if ! kill -0 $QPID 2>/dev/null; then echo "QEMU exited"; tail -50 boot.log; exit 1; fi
  sleep 10
done
ssh_pi true || { echo "no ssh"; tail -80 boot.log; exit 1; }

fail=0
check() { if ssh_pi "$2" >/tmp/out 2>&1; then echo "PASS  $1"; else echo "FAIL  $1"; sed "s/^/      /" /tmp/out | tail -15; fail=1; fi; }
check "broker service active"   "systemctl is-active piagent-broker"
check "brain service active"    "systemctl is-active piagent-brain"
check "agent user exists"       "id agent && ! id -nG agent | grep -qw agentctl"
check "broker socket perms"     "stat -c %U:%G:%a /run/piagent/broker.sock | grep -q root:agentsock:660"
check "web token not readable by agent" "! sudo -u agent cat /var/lib/piagent/web.token"
check "agent CLI status"        "agent status | grep -q autonomy"
check "D-Bus service"           "busctl call org.piagent.Agent1 /org/piagent/Agent1 org.piagent.Agent1 Status | grep -q version"
check "web UI served"           "curl -fsS http://127.0.0.1:47800/ | grep -qi \"<html\""
check "MCP rejects no token"    "test \$(curl -s -o /dev/null -w %{http_code} -X POST http://127.0.0.1:47800/mcp -d {}) = 401"
check "a11y helper loads"       "python3 -m py_compile /usr/lib/piagent/a11y.py"
check "agent desktop running"   "systemctl list-units --all \"piagent-*\" --no-legend | grep piagent-desktop | grep -q running"
check "summon hotkey installed" "grep -rq agent-summon /etc/xdg/labwc /home/pi/.config/labwc 2>/dev/null"
ssh_pi "sudo journalctl -u piagent-broker -u piagent-brain -n 40 --no-pager" || true
kill $QPID 2>/dev/null || true
exit $fail
'
