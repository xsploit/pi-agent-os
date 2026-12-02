#!/bin/bash
# The agent's Chromium, run as its own user `agentweb`: cookies, saved logins and
# pages are out of reach of the `agent` account. Only the root broker may use the
# control port (browser.nft). It draws on the agent's desktop, whose owner lets it in.
set -euo pipefail
desk="/run/user/$(id -u agent)"
for ((attempt = 0; attempt < 120; attempt++)); do
	for n in 0 1 2 3 4; do
		if [ -S "${desk}/wayland-${n}" ] && [ -w "${desk}/wayland-${n}" ]; then
			export WAYLAND_DISPLAY="${desk}/wayland-${n}"
			break 2
		fi
	done
	sleep 0.5
done
: "${WAYLAND_DISPLAY:?the agent desktop is not reachable}"
export XDG_RUNTIME_DIR="${RUNTIME_DIRECTORY:?}" XDG_SESSION_TYPE=wayland
unset DISPLAY
# Without a GPU render node (VMs, broken drivers) Chromium's GPU process can hang every renderer.
gpu_flags=()
if ! compgen -G '/dev/dri/renderD*' >/dev/null; then
	gpu_flags=(--disable-gpu --disable-gpu-compositing)
fi
# No keyring: nobody is here to answer its "choose a password" dialog, which blocks the browser.
exec chromium --ozone-platform=wayland --remote-debugging-address=127.0.0.1 \
	--remote-debugging-port=9222 --user-data-dir="${HOME}/profile" \
	--no-first-run --password-store=basic --hide-crash-restore-bubble \
	--force-renderer-accessibility "${gpu_flags[@]}" about:blank
