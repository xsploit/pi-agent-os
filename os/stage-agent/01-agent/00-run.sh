#!/bin/bash -e
set -euo pipefail

files="${STAGE_DIR}/files"
install -Dm0755 "${files}/agentd" "${ROOTFS_DIR}/usr/bin/agentd"
ln -sfn agentd "${ROOTFS_DIR}/usr/bin/agent"

for script in a11y.py agent-browser.sh agent-desktop.sh document.py engine.mjs firstboot.sh update.sh wifi-check.sh screen-idle.sh; do
	install -Dm0755 "${files}/${script}" "${ROOTFS_DIR}/usr/lib/piagent/${script}"
done
for unit in piagent-broker piagent-brain piagent-browser piagent-desktop piagent-firstboot piagent-ollama; do
	install -Dm0644 "${files}/${unit}.service" "${ROOTFS_DIR}/etc/systemd/system/${unit}.service"
done
install -Dm0644 "${files}/org.piagent.Agent1.conf" \
	"${ROOTFS_DIR}/usr/share/dbus-1/system.d/org.piagent.Agent1.conf"
install -Dm0644 "${files}/update.pub" "${ROOTFS_DIR}/usr/lib/piagent/update.pub"
install -Dm0644 "${files}/piagent-update.service" "${ROOTFS_DIR}/etc/systemd/system/piagent-update.service"
install -Dm0644 "${files}/piagent-update.timer" "${ROOTFS_DIR}/etc/systemd/system/piagent-update.timer"
install -Dm0644 "${files}/piagent-wifi.service" "${ROOTFS_DIR}/etc/systemd/system/piagent-wifi.service"
install -Dm0644 "${files}/piagent-wifi.timer" "${ROOTFS_DIR}/etc/systemd/system/piagent-wifi.timer"
install -d "${ROOTFS_DIR}/etc/NetworkManager/conf.d" "${ROOTFS_DIR}/etc/systemd/journald.conf.d"
printf "[connection]
wifi.powersave=2
" > "${ROOTFS_DIR}/etc/NetworkManager/conf.d/piagent.conf"
printf "[Journal]
Storage=persistent
SystemMaxUse=100M
" > "${ROOTFS_DIR}/etc/systemd/journald.conf.d/piagent.conf"
install -Dm0644 "${files}/piagent-screen.desktop" "${ROOTFS_DIR}/etc/xdg/autostart/piagent-screen.desktop"
install -Dm0644 "${files}/piagent-tailnet.service" "${ROOTFS_DIR}/etc/systemd/system/piagent-tailnet.service"
install -Dm0644 "${files}/tailnet.nft" "${ROOTFS_DIR}/usr/lib/piagent/tailnet.nft"
install -Dm0644 "${files}/browser.nft" "${ROOTFS_DIR}/usr/lib/piagent/browser.nft"
install -Dm0644 "${files}/piagent.sysusers" "${ROOTFS_DIR}/usr/lib/sysusers.d/piagent.conf"
install -Dm0644 "${files}/piagent.tmpfiles" "${ROOTFS_DIR}/usr/lib/tmpfiles.d/piagent.conf"
install -Dm0644 "${files}/agent-path.sh" "${ROOTFS_DIR}/etc/profile.d/piagent.sh"
install -d -m0755 "${ROOTFS_DIR}/etc/piagent/labwc"
install -Dm0644 "${files}/agent.toml" "${ROOTFS_DIR}/etc/piagent/agent.toml"
if [ "${FIRST_USER_NAME}" != pi ]; then
	sed -i "1i [general]\nsession_user = \"${FIRST_USER_NAME}\"   # the human's desktop user, set by the image build\n" "${ROOTFS_DIR}/etc/piagent/agent.toml"
fi
install -Dm0644 "${files}/firstboot.conf" "${ROOTFS_DIR}/etc/piagent/firstboot.conf"
if [ ! -e "${ROOTFS_DIR}/etc/piagent/keys.env" ]; then
	install -Dm0600 "${files}/keys.env" "${ROOTFS_DIR}/etc/piagent/keys.env"
fi
if [ ! -e "${ROOTFS_DIR}/etc/piagent/secrets.toml" ]; then
	install -Dm0600 "${files}/secrets.toml" "${ROOTFS_DIR}/etc/piagent/secrets.toml"
fi

on_chroot <<'EOF'
set -euo pipefail
if [ "${FIRST_USER_NAME}" = agent ]; then
	echo "stage-agent: FIRST_USER_NAME must be separate from the agent system account." >&2
	exit 1
fi
for group in agent agentsock agentctl video render audio gpio i2c spi; do
	groupadd -fr "${group}"
done
if ! id agent >/dev/null 2>&1; then
	useradd --system --create-home --home-dir /home/agent --shell /bin/bash --gid agent agent
fi
# Set the complete supplementary group list, including on a resumed build.
# no "input" group: it would expose the human's keystrokes via /dev/input
usermod --groups agentsock,video,render,audio,gpio,i2c,spi agent
systemd-sysusers /usr/lib/sysusers.d/piagent.conf
systemd-tmpfiles --create /usr/lib/tmpfiles.d/piagent.conf
usermod --append --groups agentsock,agentctl "${FIRST_USER_NAME}"
install -d -o root -g root -m0755 /var/lib/piagent /var/lib/systemd/linger
install -d -o agent -g agent -m0755 /home/agent/work
# hooks are root-owned: only the human can add them; they run as agent
install -d -o root -g root -m0755 /etc/piagent/hooks.d
# signed updates are dropped here by the human
install -d -o "${FIRST_USER_NAME}" -g "${FIRST_USER_NAME}" -m0700 /var/lib/piagent-updates
install -m0644 /dev/null /var/lib/systemd/linger/agent

# logind's user manager owns the runtime directory and session bus used by
# both labwc and the broker. Resolve the image's UID before enabling the unit.
install -d -m0755 /etc/systemd/system/piagent-desktop.service.d
uid="$(id -u agent)"
printf '[Unit]\nRequires=user@%s.service\nAfter=user@%s.service\n' "${uid}" "${uid}" \
	> /etc/systemd/system/piagent-desktop.service.d/user-session.conf

systemctl enable piagent-broker.service piagent-brain.service \
	piagent-desktop.service piagent-browser.service piagent-firstboot.service piagent-update.timer piagent-wifi.timer piagent-tailnet.service
EOF
