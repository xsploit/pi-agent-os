#!/bin/bash -e
set -euo pipefail

files="${STAGE_DIR}/files"
install -Dm0755 "${files}/agent-summon" "${ROOTFS_DIR}/usr/bin/agent-summon"
install -Dm0755 "${files}/agent-ask-file" "${ROOTFS_DIR}/usr/lib/piagent/agent-ask-file"
install -Dm0644 "${files}/piagent.desktop" "${ROOTFS_DIR}/usr/share/applications/piagent.desktop"
install -Dm0644 "${files}/piagent.svg" "${ROOTFS_DIR}/usr/share/icons/hicolor/scalable/apps/piagent.svg"
install -Dm0644 "${files}/piagent-ask.desktop" "${ROOTFS_DIR}/usr/share/file-manager/actions/piagent-ask.desktop"

# Raspberry Pi OS launches labwc-pi with --merge-config. Add to the existing
# system file so user bindings retain precedence and no user rc.xml is created.
on_chroot <<'EOF'
set -euo pipefail
python3 - <<'PY'
from pathlib import Path
import re
import xml.etree.ElementTree as ET

path = Path("/etc/xdg/labwc/rc.xml")
path.parent.mkdir(parents=True, exist_ok=True)
xml = path.read_text() if path.exists() else "<labwc_config>\n  <keyboard>\n    <default />\n  </keyboard>\n</labwc_config>\n"
root = ET.fromstring(xml)
for binding in root.findall("./{*}keyboard/{*}keybind"):
    if binding.get("key", "").casefold() in {"w-space", "super-space"}:
        print("piagent: keeping the existing system Super+Space binding.")
        break
else:
    keybind = ('    <keybind key="W-space">\n'
               '      <action name="Execute" command="/usr/bin/agent-summon" />\n'
               '    </keybind>\n')
    if root.find("./{*}keyboard") is None:
        anchor = r"(?m)^\s*</(?:openbox_config|labwc_config)>"
        keybind = "  <keyboard>\n    <default />\n" + keybind + "  </keyboard>\n"
    else:
        anchor = r"(?m)^[ \t]*</keyboard>"
    updated, count = re.subn(anchor, lambda match: keybind + match[0], xml, count=1)
    if not count:
        raise SystemExit(f"piagent: cannot locate a safe insertion point in {path}")
    ET.fromstring(updated)
    path.write_text(updated)
PY
EOF
