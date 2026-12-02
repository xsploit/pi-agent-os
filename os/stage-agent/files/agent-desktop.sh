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
# The browser runs as its own user (piagent-browser.service); let exactly that user draw here.
if id agentweb >/dev/null 2>&1; then
	setfacl -m u:agentweb:x "${XDG_RUNTIME_DIR}"
	setfacl -m u:agentweb:rw "${XDG_RUNTIME_DIR}/${WAYLAND_DISPLAY}"
fi

# If a component exits, systemd clears the service cgroup before restarting.
wait -n
