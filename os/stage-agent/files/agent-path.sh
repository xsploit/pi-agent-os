#!/bin/bash -e

# Sourced from /etc/profile by the agent's login shell, including broker jobs.
if [ "$(id -un)" = agent ]; then
	export PATH="/home/agent/.local/bin:${PATH}"
	if [ -r /var/lib/piagent/mcp.token ]; then
		PIAGENT_MCP_TOKEN="$(cat /var/lib/piagent/mcp.token)"
		export PIAGENT_MCP_TOKEN
	fi
fi
