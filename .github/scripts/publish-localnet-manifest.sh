#!/usr/bin/env bash

set -euo pipefail

: "${IMAGE:?IMAGE is required}"
: "${TAG:?TAG is required}"
: "${SHA:?SHA is required}"
: "${PUBLISH_LATEST:?PUBLISH_LATEST is required}"
release_tag="${RELEASE_TAG:-}"

descriptor_dir="${1:-image-descriptors}"

[[ "$SHA" =~ ^[0-9a-f]{40}$ ]] || {
  echo "SHA must be a full lowercase commit SHA: $SHA" >&2
  exit 1
}

read_source() {
  local arch="$1"
  local descriptor="$descriptor_dir/$arch.txt"
  local source digest

  [[ -s "$descriptor" ]] || {
    echo "missing $arch image descriptor: $descriptor" >&2
    return 1
  }

  IFS= read -r source < "$descriptor"
  digest="${source#"$IMAGE@"}"
  [[ "$source" == "$IMAGE@$digest" && "$digest" =~ ^sha256:[0-9a-f]{64}$ ]] || {
    echo "invalid $arch image descriptor: $source" >&2
    return 1
  }

  printf '%s' "$source"
}

amd64_source="$(read_source amd64)"
arm64_source="$(read_source arm64)"

tags=(--tag "$IMAGE:$TAG")
# Only main's own push run writes the tag by which its images are reused.
case "${MAIN_PUSH:-}" in
  true) tags+=(--tag "$IMAGE:sha-$SHA") ;;
  false) ;;
  *) echo "MAIN_PUSH must be true or false" >&2; exit 1 ;;
esac
if [[ -n "$release_tag" ]]; then
  [[ "$release_tag" =~ ^v[0-9]+$ ]] || {
    echo "RELEASE_TAG must look like vN: $release_tag" >&2
    exit 1
  }
  tags+=(--tag "$IMAGE:$release_tag")
fi
case "$PUBLISH_LATEST" in
  true)
    tags+=(--tag "$IMAGE:latest")
    ;;
  false)
    ;;
  *)
    echo "PUBLISH_LATEST must be true or false: $PUBLISH_LATEST" >&2
    exit 1
    ;;
esac

docker buildx imagetools create \
  "${tags[@]}" \
  --annotation "index:org.opencontainers.image.description=Subtensor local development network for CI and local testing" \
  --annotation "index:org.opencontainers.image.source=https://github.com/RaoFoundation/subtensor" \
  --annotation "index:org.opencontainers.image.licenses=Apache-2.0" \
  "$amd64_source" \
  "$arm64_source"
