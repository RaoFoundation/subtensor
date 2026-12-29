#!/bin/bash

set -euo pipefail

# Pinned to the commit behind srtool v0.18.3 so the builder cannot change
# under a re-used tag. Optional first argument overrides the image tag.
#
# Builds the image from source by default. scripts/verify-upgrade.sh, the
# srtool verification jobs, and the image publisher
# (.github/workflows/srtool-image.yml) always do, so they never trust a
# registry. With SRTOOL_USE_PREBUILT=1 the script instead pulls the image
# pinned by digest in scripts/srtool/prebuilt-image, provided that image was
# built from this exact recipe (Dockerfile + this script); otherwise, or if the
# pull or tag fails, it builds from source.
#
# Any existing local image under the tag is removed first, so the tag only
# exists afterwards if this run produced it: a stale or foreign local image
# can never stand in for the builder.
IMAGE_TAG="${1:-srtool}"
RUSTC_VERSION="1.101.0"
SRTOOL_COMMIT="0a446889c5e60abe92a41e426377276f5c7295e6"
SRTOOL_CONTEXT="https://github.com/paritytech/srtool.git#${SRTOOL_COMMIT}"
SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
DOCKERFILE="${SCRIPT_DIR}/Dockerfile"
PREBUILT_PIN_FILE="${SCRIPT_DIR}/prebuilt-image"
PREBUILT_PIN_RE='^ghcr\.io/raofoundation/subtensor-srtool@sha256:[0-9a-f]{64}$'
RECIPE_LABEL="subtensor.srtool.recipe-sha256"

sha256_stdin() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum | cut -d ' ' -f 1
  else
    shasum -a 256 | cut -d ' ' -f 1
  fi
}

# Identifies the inputs of the image, recorded as a label so a pinned image
# built from an older recipe is never used in place of the current one.
RECIPE_SHA256="$(cat "${DOCKERFILE}" "${SCRIPT_DIR}/build-srtool-image.sh" | sha256_stdin)"

remove_tag() {
  docker image inspect "${IMAGE_TAG}" >/dev/null 2>&1 || return 0
  docker image rm --force --no-prune "${IMAGE_TAG}" >/dev/null || return 1
  if docker image inspect "${IMAGE_TAG}" >/dev/null 2>&1; then
    echo >&2 "Could not remove the existing ${IMAGE_TAG} image."
    return 1
  fi
}

# Every docker call is checked explicitly: errexit does not apply inside a
# function called as a condition.
use_prebuilt() {
  local pin attempt pulled recipe pinned_id tagged_id
  pin="$(grep -v '^#' "${PREBUILT_PIN_FILE}" | tr -d '[:space:]' || true)"
  if [ -z "${pin}" ]; then
    echo >&2 "No prebuilt srtool image is pinned; building from source."
    return 1
  fi
  # Only an immutable digest reference is accepted, never a tag.
  if ! [[ "${pin}" =~ ${PREBUILT_PIN_RE} ]]; then
    echo >&2 "${PREBUILT_PIN_FILE} must hold ghcr.io/raofoundation/subtensor-srtool@sha256:<digest>, found: ${pin}"
    exit 1
  fi

  pulled=0
  for attempt in 1 2 3 4 5; do
    if docker pull --platform linux/amd64 "${pin}"; then
      pulled=1
      break
    fi
    if [ "${attempt}" -lt 5 ]; then
      sleep "$((10 * attempt))"
    fi
  done
  if [ "${pulled}" != 1 ]; then
    echo >&2 "Could not pull ${pin}; building from source."
    return 1
  fi

  if ! recipe="$(docker image inspect --format "{{index .Config.Labels \"${RECIPE_LABEL}\"}}" "${pin}")"; then
    echo >&2 "Could not inspect ${pin}; building from source."
    return 1
  fi
  if [ "${recipe}" != "${RECIPE_SHA256}" ]; then
    echo >&2 "Pinned srtool image ${pin} was built from recipe ${recipe:-<none>}, not ${RECIPE_SHA256}; building from source."
    return 1
  fi
  if ! pinned_id="$(docker image inspect --format '{{.Id}}' "${pin}")" || [ -z "${pinned_id}" ]; then
    echo >&2 "Could not read the image ID of ${pin}; building from source."
    return 1
  fi
  if ! docker tag "${pin}" "${IMAGE_TAG}"; then
    echo >&2 "Could not tag ${pin} as ${IMAGE_TAG}; building from source."
    return 1
  fi
  if ! tagged_id="$(docker image inspect --format '{{.Id}}' "${IMAGE_TAG}")" || [ "${tagged_id}" != "${pinned_id}" ]; then
    echo >&2 "${IMAGE_TAG} is ${tagged_id:-<missing>}, not the pinned image ${pinned_id}; building from source."
    return 1
  fi
  echo "Using pinned srtool image ${pin} (${pinned_id}) as ${IMAGE_TAG}"
}

remove_tag
if [ "${SRTOOL_USE_PREBUILT:-0}" = "1" ]; then
  if use_prebuilt; then
    exit 0
  fi
  remove_tag
fi

build_image() {
  local ubuntu_mirror="$1"

  docker build \
    --platform linux/amd64 \
    --build-arg RUSTC_VERSION="${RUSTC_VERSION}" \
    --build-arg UBUNTU_MIRROR="${ubuntu_mirror}" \
    --build-arg IMAGE_RECIPE="${RECIPE_SHA256}" \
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
