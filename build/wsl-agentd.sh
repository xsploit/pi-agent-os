#!/bin/bash
# Unit tests, the aarch64 binary and the e2e suite from the Windows working tree, inside the WSL build system.
set -euo pipefail
SRC="${SRC:-$(cd "$(dirname "$0")/.." && pwd)}"; W=/root/work; mkdir -p $W
rsync -a --delete --exclude .git --exclude upstream --exclude build/out "$SRC/" $W/; cd $W
find agentd build tests os -type f \( -name '*.sh' -o -name '*.rs' -o -name '*.toml' -o -name '*.py' -o -name '*.html' \) -exec sed -i 's/\r$//' {} +
docker build -q -t piagent-builder -f build/Dockerfile.build build >/dev/null
docker run --rm -v "$W:/src" -v piagent-cargo:/usr/local/cargo/registry -v piagent-target:/target piagent-builder bash -c 'cargo test 2>&1' > /root/ct.log || { grep -E '^error|panicked|FAILED' -A6 /root/ct.log | head -40; exit 1; }
grep 'test result' /root/ct.log
bash build/build-agentd.sh all > /root/b.log 2>&1 || { tail -20 /root/b.log; exit 1; }
bash tests/e2e/run.sh > /root/e.log 2>&1 && r=0 || r=$?; echo "e2e exit $r, $(grep -c '^PASS ' /root/e.log) passed"; grep -E '^FAIL' /root/e.log || true
[ $r = 0 ]; mkdir -p "$SRC/build/out/aarch64"; cp build/out/aarch64/agentd "$SRC/build/out/aarch64/agentd"; echo binary copied
