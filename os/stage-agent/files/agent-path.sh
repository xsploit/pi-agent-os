#!/bin/bash -e

# Sourced from /etc/profile by the agent's login shell, including broker jobs.
if [ "$(id -un)" = agent ]; then
	export PATH="/home/agent/.local/bin:${PATH}"
	# no shared broker token here: a coding engine gets one bound to the task that started it
fi
