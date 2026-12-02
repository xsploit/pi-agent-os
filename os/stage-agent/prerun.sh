#!/bin/bash -e

if [ ! -s "${STAGE_DIR}/files/agentd" ]; then
	echo "stage-agent: missing files/agentd. Run build/build-image.sh with the AArch64 agentd artifact." >&2
	exit 1
fi

if [ "${ARCH}" != arm64 ]; then
	echo "stage-agent: agentd requires an arm64 pi-gen root filesystem (got ${ARCH})." >&2
	exit 1
fi

if [ ! -d "${ROOTFS_DIR}" ]; then
	copy_previous
fi
