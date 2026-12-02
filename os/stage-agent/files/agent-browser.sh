#!/bin/bash
# The agent's browser on its own screen, all owned by the user `agentweb`: pages,
# cookies, saved logins and what the human types during "take over" are out of
# reach of the `agent` account. Control port and screen are for the root broker
# only (browser.nft).
set -euo pipefail
export XDG_RUNTIME_DIR="${RUNTIME_DIRECTORY:?}"
export XDG_SESSION_TYPE=wayland XDG_CURRENT_DESKTOP=labwc
export WLR_BACKENDS=headless WLR_LIBINPUT_NO_DEVICES=1 WLR_HEADLESS_OUTPUTS=1 WLR_RENDERER=pixman
unset DISPLAY WAYLAND_DISPLAY

labwc -C /etc/piagent/labwc &
compositor="$!"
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
wayvnc -C /dev/null 127.0.0.1 5902 &

# Without a GPU render node (VMs, broken drivers) Chromium's GPU process can hang every renderer.
gpu_flags=()
if ! compgen -G '/dev/dri/renderD*' >/dev/null; then
	gpu_flags=(--disable-gpu --disable-gpu-compositing)
fi
# No keyring: nobody is here to answer its "choose a password" dialog, which blocks the browser.
chromium --ozone-platform=wayland --remote-debugging-address=127.0.0.1 \
	--remote-debugging-port=9222 --user-data-dir="${HOME}/profile" \
	--no-first-run --password-store=basic --hide-crash-restore-bubble --start-maximized \
	--force-renderer-accessibility "${gpu_flags[@]}" about:blank &

# If a component exits, systemd clears the service cgroup before restarting.
wait -n
