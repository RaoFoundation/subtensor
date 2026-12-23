#!/usr/bin/env bash
# Looks for the image an earlier run already published from the same commit, so
# a network branch that moves to that commit only needs a new tag. Every
# publisher run also tags its image sha-<commit>.
#
# Writes published=<index digest>, amd64=<digest> and arm64=<digest> to
# $GITHUB_OUTPUT when the image exists for both platforms and both carry this
# commit as their revision label. Writes nothing otherwise, and the caller
# builds. A registry or API error counts as "not published".
#
# Usage: IMAGE=ghcr.io/<owner>/<name> SHA=<commit> find-published-image.sh
# With WAIT_FOR_WORKFLOW=<file name>, first waits while another push run of that
# workflow still builds this commit: it started earlier, so it finishes earlier
# than a new build.

set -euo pipefail

: "${IMAGE:?IMAGE is required}"
: "${SHA:?SHA is required}"
: "${GITHUB_OUTPUT:?GITHUB_OUTPUT is required}"
[[ "$SHA" =~ ^[0-9a-f]{40}$ ]] || { echo "SHA must be a full commit SHA: $SHA" >&2; exit 2; }
index=$(mktemp)
trap 'rm -f "$index"' EXIT

find_image() {
  local arch digest revision outputs
  docker buildx imagetools inspect --raw "$IMAGE:sha-$SHA" > "$index" || return 1
  outputs="published=sha256:$(sha256sum "$index" | cut -d ' ' -f 1)"
  for arch in amd64 arm64; do
    digest=$(jq -er --arg arch "$arch" \
      '[.manifests[] | select(.platform.os == "linux" and .platform.architecture == $arch) | .digest]
       | if length == 1 then .[0] else error("expected one manifest") end' "$index") || return 1
    revision=$(docker buildx imagetools inspect "$IMAGE@$digest" --format '{{json .Image}}' \
      | jq -er '.config.Labels["org.opencontainers.image.revision"]') || return 1
    [ "$revision" = "$SHA" ] || { echo "$IMAGE@$digest was built from $revision, not $SHA" >&2; return 1; }
    outputs+=$'\n'"$arch=$digest"
  done
  echo "$outputs" | tee -a "$GITHUB_OUTPUT"
}

# The mainnet branch is left out: its next run waits for this one.
other_builds() {
  [ -n "${WAIT_FOR_WORKFLOW:-}" ] || { echo 0; return; }
  gh api "repos/$GITHUB_REPOSITORY/actions/workflows/$WAIT_FOR_WORKFLOW/runs?head_sha=$SHA&event=push&per_page=50" \
    --jq '[.workflow_runs[] | select(.status != "completed" and .head_branch != "mainnet")] | length' || echo 0
}

deadline=$(( $(date +%s) + ${WAIT_MINUTES:-100} * 60 ))
while :; do
  # Read first: a run that ends right after this has published its image.
  building=$(other_builds)
  if find_image; then
    echo "$IMAGE already has an image for $SHA."
    exit 0
  fi
  [ "$building" -gt 0 ] && [ "$(date +%s)" -lt "$deadline" ] || break
  echo "$building other run(s) still build $SHA; waiting."
  sleep "${POLL_SECONDS:-60}"
done
echo "$IMAGE has no image for $SHA yet; building it."
