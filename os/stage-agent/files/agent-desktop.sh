#!/bin/bash -e
set -euo pipefail

XDG_RUNTIME_DIR="/run/user/$(id -u)"
export XDG_RUNTIME_DIR
export DBUS_SESSION_BUS_ADDRESS="unix:path=${XDG_RUNTIME_DIR}/bus"
export XDG_SESSION_TYPE=wayland XDG_CURRENT_DESKTOP=labwc
export GTK_A11Y=atspi
unset DISPLAY WAYLAND_DISPLAY

# Use a dedicated config directory so the agent never inherits the human Pi panel.
labwc -C /etc/piagent/labwc &
compositor="$!"

# labwc assigns the socket name. Wait until it accepts Wayland clients.
for ((attempt = 0; attempt < 100; attempt++)); do
	kill -0 "${compositor}"
	for socket in "${XDG_RUNTIME_DIR}"/wayland-*; do
		if [ -S "${socket}" ]; then
			export WAYLAND_DISPLAY="${socket##*/}"
			break 2
		fi
	done
	sleep 0.1
done
: "${WAYLAND_DISPLAY:?labwc did not create a Wayland socket}"
dbus-update-activation-environment --systemd WAYLAND_DISPLAY XDG_SESSION_TYPE XDG_CURRENT_DESKTOP GTK_A11Y

wayvnc -C /dev/null 127.0.0.1 5901 &
websockify --web /usr/share/novnc 127.0.0.1:6080 127.0.0.1:5901 &
# Without a GPU render node (VMs, broken drivers) Chromium's GPU process can
# hang every renderer; fall back to software rendering there. Real Pis keep V3D.
gpu_flags=()
if ! compgen -G '/dev/dri/renderD*' >/dev/null; then
	gpu_flags=(--disable-gpu --disable-gpu-compositing)
fi
# No keyring: nobody is here to answer its "choose a password" dialog, which blocks the browser.
chromium --ozone-platform=wayland --remote-debugging-address=127.0.0.1 \
	--remote-debugging-port=9222 --user-data-dir="${HOME}/.local/share/piagent-browser" \
	--no-first-run --password-store=basic --hide-crash-restore-bubble --force-renderer-accessibility "${gpu_flags[@]}" about:blank &

# If a component exits, systemd clears the service cgroup before restarting.
wait -n
