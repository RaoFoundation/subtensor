#!/usr/bin/env bash
# Looks for the image main's own push run already published from the same
# commit, so a network branch that moves to that commit only needs a new tag.
# That run tags its image sha-<commit> and signs its provenance.
#
# Anyone who can push an image can also set tags and labels, so those only help
# to find it. What decides is the signed provenance: GitHub must confirm that a
# push run of this workflow file, on main, at this commit, published this digest.
#
# Writes published=<index digest>, amd64=<digest> and arm64=<digest> to
# $GITHUB_OUTPUT when that holds and the image exists for both platforms. Writes
# nothing otherwise, and the caller builds. A registry or API error counts as
# "not published".
#
# Usage: IMAGE=ghcr.io/<owner>/<name> SHA=<commit> WORKFLOW=<file name> \
#   find-published-image.sh
# With WAIT=true, first waits while another push run of that workflow still
# builds this commit: it started earlier, so it finishes earlier than a new build.

set -euo pipefail

: "${IMAGE:?IMAGE is required}"
: "${SHA:?SHA is required}"
: "${WORKFLOW:?WORKFLOW is required}"
: "${GITHUB_REPOSITORY:?GITHUB_REPOSITORY is required}"
: "${GITHUB_OUTPUT:?GITHUB_OUTPUT is required}"
[[ "$SHA" =~ ^[0-9a-f]{40}$ ]] || { echo "SHA must be a full commit SHA: $SHA" >&2; exit 2; }
index=$(mktemp)
trap 'rm -f "$index"' EXIT

built_by_main() {
  local push_runs
  push_runs=$(gh attestation verify "oci://$IMAGE@$1" --repo "$GITHUB_REPOSITORY" \
    --cert-identity "https://github.com/$GITHUB_REPOSITORY/.github/workflows/$WORKFLOW@refs/heads/main" \
    --source-ref refs/heads/main --source-digest "$SHA" --deny-self-hosted-runners --format json \
    --jq '[.[] | select(.verificationResult.signature.certificate.buildTrigger == "push")] | length') || return 1
  [[ "$push_runs" =~ ^[1-9][0-9]*$ ]]
}

find_image() {
  local arch digest published revision outputs
  docker buildx imagetools inspect --raw "$IMAGE:sha-$SHA" > "$index" || return 1
  published="sha256:$(sha256sum "$index" | cut -d ' ' -f 1)"
  built_by_main "$published" || {
    echo "$IMAGE@$published has no provenance from a push run of $WORKFLOW on main at $SHA" >&2
    return 1
  }
  outputs="published=$published"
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
  [ "${WAIT:-false}" = true ] || { echo 0; return; }
  gh api "repos/$GITHUB_REPOSITORY/actions/workflows/$WORKFLOW/runs?head_sha=$SHA&event=push&per_page=50" \
    --jq '[.workflow_runs[] | select(.status != "completed" and .head_branch != "mainnet")] | length' || echo 0
}

deadline=$(( $(date +%s) + ${WAIT_MINUTES:-100} * 60 ))
while :; do
  # Read first: a run that ends right after this has published and signed its image.
  building=$(other_builds)
  if find_image; then
    echo "$IMAGE already has an image for $SHA."
    exit 0
  fi
  [ "$building" -gt 0 ] && [ "$(date +%s)" -lt "$deadline" ] || break
  echo "$building other run(s) still build $SHA; waiting."
  sleep "${POLL_SECONDS:-60}"
done
echo "$IMAGE has no reusable image for $SHA; building it."
