#!/bin/sh
# From a clean debian:trixie container, run: sh tests/documents/run.sh
set -eu
cd "$(dirname "$0")/../.."
if [ "$(id -u)" = 0 ]; then
    apt-get update -qq
    DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
        python3-docx python3-odf python3-openpyxl weasyprint python3-markdown \
        fonts-dejavu-core libreoffice-impress poppler-utils
    id agent >/dev/null 2>&1 || useradd -m agent
    artifacts=$(mktemp -d)
    chown agent "$artifacts"
    exec runuser -u agent -- python3 tests/documents/test_documents.py "$artifacts"
fi
exec python3 tests/documents/test_documents.py "$(mktemp -d)"
