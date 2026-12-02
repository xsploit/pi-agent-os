#!/bin/bash -e

# lswt is absent from both trixie package indexes. Build the pinned release
# in the target rootfs so it uses the same Wayland ABI as the installed tools.
on_chroot <<'EOF'
set -euo pipefail
if [ -x /usr/local/bin/lswt ] && [ -f /usr/local/share/doc/lswt/v2.0.0 ]; then
	exit 0
fi
tmp="$(mktemp -d)"
trap 'rm -rf -- "${tmp}"' EXIT
cd "${tmp}"
curl -fsSLo lswt.tar.gz --retry 3 https://git.sr.ht/~leon_plickat/lswt/archive/v2.0.0.tar.gz
printf '%s  %s\n' 8e23cc5c00bb715b0a1610938111cb76eb9efe1eea87408123620a8a7155e6ab lswt.tar.gz | sha256sum --check
tar -xzf lswt.tar.gz
previous_manual="$(apt-mark showmanual)"
apt-get install -y --no-install-recommends gcc libc6-dev make libwayland-dev
make -C lswt-v2.0.0
make -C lswt-v2.0.0 install
# Retain packages already marked manual in the desktop image.
for package in gcc libc6-dev make libwayland-dev; do
	if ! grep -Fxq "${package}" <<< "${previous_manual}"; then
		apt-mark auto "${package}"
	fi
done
install -Dm0644 /dev/null /usr/local/share/doc/lswt/v2.0.0
EOF
