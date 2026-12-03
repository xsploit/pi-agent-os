#!/bin/bash -e
set -euo pipefail
umask 077

as_agent() {
	runuser -u agent -- env HOME=/home/agent PATH="/home/agent/.local/bin:${PATH}" "$@"
}

install_ollama() (
	# Keep server files root-owned. Download the arm64 release directly.
	install -d -m0755 /opt/piagent
	tmp="$(mktemp -d /opt/piagent/.ollama.XXXXXXXX)"
	trap 'rm -rf -- "${tmp}"' EXIT
	if [ ! -x /opt/piagent/ollama/bin/ollama ]; then
		curl -fsSLo "${tmp}/ollama.tar.zst" --retry 3 \
			https://github.com/ollama/ollama/releases/latest/download/ollama-linux-arm64.tar.zst
		install -d -m0755 "${tmp}/ollama"
		tar --zstd --extract --file="${tmp}/ollama.tar.zst" --directory="${tmp}/ollama" \
			--no-same-owner --no-same-permissions
		test -x "${tmp}/ollama/bin/ollama"
		# DynamicUser must be able to traverse the install and load its libraries.
		chmod -R a+rX "${tmp}/ollama"
		mv -T "${tmp}/ollama" /opt/piagent/ollama
	fi
	systemctl enable --now piagent-ollama.service
	for ((attempt = 0; attempt < 30; attempt++)); do
		if curl -fsS --max-time 1 http://127.0.0.1:11434/api/version >/dev/null 2>&1; then
			as_agent /opt/piagent/ollama/bin/ollama pull "${OLLAMA_MODEL}"
			return
		fi
		sleep 1
	done
	echo "piagent-firstboot: Ollama did not become ready." >&2
	return 1
)

cd /home/agent
if ! timeout 120s bash -c '
	until curl -fsS --max-time 5 https://registry.npmjs.org/-/ping >/dev/null 2>&1; do
		sleep 3
	done
'; then
	echo "piagent-firstboot: npm registry unavailable. Will retry next boot."
	exit 0
fi
if ! as_agent test -s /var/lib/piagent/mcp.token || ! as_agent test -r /var/lib/piagent/mcp.token; then
	echo "piagent-firstboot: broker MCP token unavailable. Will retry next boot."
	exit 0
fi

if ! as_agent test -x /home/agent/.local/bin/claude || ! as_agent test -x /home/agent/.local/bin/codex; then
	echo "piagent-firstboot: installing Claude Code and Codex."
	as_agent npm install -g --prefix /home/agent/.local @anthropic-ai/claude-code @openai/codex@0.172.0
fi
# The SDKs behind run_coding_engine (engine.mjs), pinned together with the code that uses them.
if ! as_agent test -d /home/agent/.local/lib/engines/node_modules/@openai/codex-sdk; then
	as_agent npm install --prefix /home/agent/.local/lib/engines --no-audit --no-fund 		@anthropic-ai/claude-agent-sdk@0.3.334 @openai/codex-sdk@0.173.0 @muse-code/sdk@1.4.25
fi
as_agent claude mcp remove piagent --scope user >/dev/null 2>&1 || true
# Claude expands the header variable at runtime. Keep the token out of argv.
# shellcheck disable=SC2016
as_agent claude mcp add --scope user --transport http piagent http://127.0.0.1:47800/mcp \
	--header 'Authorization: Bearer ${PIAGENT_MCP_TOKEN}'

# Run as agent before touching any agent-owned paths. Preserve unrelated TOML.
as_agent python3 - <<'PY'
import os
from pathlib import Path
import tempfile
import tomllib

config = Path.home() / ".codex/config.toml"
config.parent.mkdir(mode=0o700, exist_ok=True)
original = config.read_text() if config.exists() else ""
server = {
    "url": "http://127.0.0.1:47800/mcp",
    "bearer_token_env_var": "PIAGENT_MCP_TOKEN",
}
existing = tomllib.loads(original).get("mcp_servers", {}).get("piagent")
if existing is None:
    entry = '\n[mcp_servers.piagent]\n'
    entry += "".join(f'{key} = "{value}"\n' for key, value in server.items())
    updated = original + entry
    tomllib.loads(updated)
    with tempfile.NamedTemporaryFile(mode="w", dir=config.parent, delete=False) as out:
        out.write(updated)
    os.replace(out.name, config)
elif any(existing.get(key) != value for key, value in server.items()):
    raise SystemExit("piagent-firstboot: Codex already has a different piagent MCP server.")
PY

# shellcheck source=/dev/null
source /etc/piagent/firstboot.conf
if [ "${MUSE:-0}" = 1 ] && ! as_agent test -x /home/agent/.local/bin/muse; then
	echo "piagent-firstboot: installing Muse Code."
	as_agent bash -c 'set -o pipefail; curl -fsSL --max-time 120 https://dev.meta.ai/install.sh | timeout 300 bash' </dev/null \
		|| echo "piagent-firstboot: Muse Code could not be installed on this device."
fi
if [ "${OLLAMA}" = 1 ]; then
	echo "piagent-firstboot: installing Ollama and pulling ${OLLAMA_MODEL}."
	install_ollama
fi
touch /var/lib/piagent/.firstboot-done
echo "piagent-firstboot: setup complete."
