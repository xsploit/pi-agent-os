#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."
[[ -f build/out/x86_64/agentd ]] || bash build/build-agentd.sh x86_64
docker build --platform linux/amd64 -f tests/e2e/Dockerfile -t piagent-e2e .
docker run --rm --init --network none --shm-size 256m --platform linux/amd64 piagent-e2e
