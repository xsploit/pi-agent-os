#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
case ${1:-all} in
    all) arches=(x86_64 aarch64);;
    aarch64|x86_64) arches=("$1");;
    *) echo "Usage: $0 [aarch64|x86_64|all]" >&2; exit 2;;
esac
root=$PWD
if command -v cygpath >/dev/null; then
    root=$(cygpath -am "$PWD")
    export MSYS_NO_PATHCONV=1
fi
docker build --platform linux/amd64 -t piagent-builder -f build/Dockerfile.build build
for arch in "${arches[@]}"; do
    mkdir -p "build/out/$arch"
    docker run --rm --platform linux/amd64 -v "$root:/src" \
        -v piagent-cargo:/usr/local/cargo/registry -v piagent-target:/target \
        piagent-builder bash -euo pipefail -c '
        triple="$1-unknown-linux-gnu"
        cargo build --locked --release --target "$triple"
        binary="/target/$triple/release/agentd"
        file "$binary"
        machine=$(readelf -h "$binary" | awk -F: "/Machine:/{print \$2}")
        case "$1/$machine" in aarch64/*AArch64|x86_64/*X86-64) ;; *) exit 1;; esac
        for lib in $(readelf -d "$binary" | sed -n "s/.*(NEEDED).*\[\(.*\)\].*/\1/p"); do
            case "$lib" in libc.so.6|libm.so.6|libgcc_s.so.1|libpthread.so.0|libdl.so.2|librt.so.1|ld-linux-*.so.*) ;; *) echo "Unexpected dependency: $lib"; exit 1;; esac
            case "$1" in aarch64) libdir=/usr/aarch64-linux-gnu/lib;; *) libdir=/usr/lib/x86_64-linux-gnu;; esac
            test -e "$libdir/$lib"
            echo "Trixie runtime: $lib"
        done
        install -D -m755 "$binary" "/src/build/out/$1/agentd"
        chown "$2:$3" "/src/build/out/$1/agentd"
        wc -c "/src/build/out/$1/agentd"
    ' -- "$arch" "$(id -u)" "$(id -g)"
done
