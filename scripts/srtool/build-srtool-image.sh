#!/bin/bash

set -euo pipefail

# Pinned to the commit behind srtool v0.18.3 so the builder cannot change
# under a re-used tag. Usage: build-srtool-image.sh [--prebuilt] [IMAGE_TAG]
#
# By default, builds the image from source (used by scripts/verify-upgrade.sh
# and the image publisher workflow so verifiers do not have to trust a
# registry). Pass --prebuilt (or set SRTOOL_USE_PREBUILT=1) to pull the
# digest-pinned pre-built image from GHCR when configured, falling back to a
# source build if unset or unreachable.
use_prebuilt="${SRTOOL_USE_PREBUILT:-0}"
if [ "${1:-}" = "--prebuilt" ]; then
  use_prebuilt=1
  shift
fi

IMAGE_TAG="${1:-srtool}"
RUSTC_VERSION="1.89.0"
SRTOOL_COMMIT="0a446889c5e60abe92a41e426377276f5c7295e6"
SRTOOL_CONTEXT="https://github.com/paritytech/srtool.git#${SRTOOL_COMMIT}"
# Digest-pinned prebuilt image published by .github/workflows/srtool-image.yml.
# Empty until the first publication on main, then set to:
#   ghcr.io/raofoundation/subtensor-srtool@sha256:<64-hex>
SRTOOL_PREBUILT_IMAGE=""
SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
DOCKERFILE="${SCRIPT_DIR}/Dockerfile"

pull_prebuilt() {
  local ref="$1"
  local attempt
  for attempt in 1 2 3 4 5; do
    if docker pull --platform linux/amd64 "${ref}"; then
      local actual_rustc
      actual_rustc="$(docker run --rm --platform linux/amd64 --entrypoint cat "${ref}" /srtool/RUSTC_VERSION | tr -d '[:space:]')"
      if [ "${actual_rustc}" != "${RUSTC_VERSION}" ]; then
        echo >&2 "prebuilt srtool image ${ref} has RUSTC_VERSION=${actual_rustc}, expected ${RUSTC_VERSION}"
        return 1
      fi
      docker tag "${ref}" "${IMAGE_TAG}"
      echo "Pulled pinned srtool image ${ref} as ${IMAGE_TAG} (rustc ${actual_rustc})"
      return 0
    fi
    if [ "${attempt}" -lt 5 ]; then
      sleep "$((10 * attempt))"
    fi
  done
  return 1
}

if [ "${use_prebuilt}" = "1" ] && [ -n "${SRTOOL_PREBUILT_IMAGE}" ]; then
  if pull_prebuilt "${SRTOOL_PREBUILT_IMAGE}"; then
    exit 0
  fi
  echo >&2 "Falling back to building srtool image from source."
fi

build_image() {
  local ubuntu_mirror="$1"

  docker build \
    --platform linux/amd64 \
    --build-arg RUSTC_VERSION="${RUSTC_VERSION}" \
    --build-arg UBUNTU_MIRROR="${ubuntu_mirror}" \
    --build-arg IMAGE_VERSION="${SRTOOL_IMAGE_VERSION:-dev}" \
    --build-arg IMAGE_REVISION="${SRTOOL_IMAGE_REVISION:-unknown}" \
    --build-arg IMAGE_CREATED="${SRTOOL_IMAGE_CREATED:-unknown}" \
    --file - \
    --tag "${IMAGE_TAG}" \
    "${SRTOOL_CONTEXT}" < "${DOCKERFILE}"
}

# Each attempt tries the OVH mirror, then Ubuntu's geographic mirror service.
build_once() {
  if build_image "http://ubuntu.mirrors.ovh.net/ubuntu"; then
    return 0
  fi
  echo >&2 "OVH Ubuntu mirror build failed; retrying with Ubuntu's geographic mirror service."
  build_image "mirror+http://mirrors.ubuntu.com/mirrors.txt"
}

# The image build downloads apt packages, GitHub release debs, and the Rust
# toolchain; transient egress failures on CI runners (e.g. apt mirror
# timeouts) fail the build long before anything deterministic happens, so
# retry the whole build with backoff.
attempts=5
for i in $(seq 1 "$attempts"); do
  if build_once; then
    exit 0
  fi
  if [ "$i" -lt "$attempts" ]; then
    sleep_s=$((60 * i))
    echo "srtool image build failed (attempt $i/$attempts); retrying in ${sleep_s}s..." >&2
    sleep "$sleep_s"
  fi
done

echo "srtool image build failed after $attempts attempts" >&2
exit 1
