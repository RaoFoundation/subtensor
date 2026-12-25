#!/usr/bin/env bash
# Looks for an image that main's own push run already published and that a build
# of SHA would only repeat, so this push only needs new tags. That run tags its
# image sha-<commit> and signs its provenance.
#
# Such an image was built from SHA itself, or from an earlier commit from which
# nothing changed that reaches the image. classify-node-changes.sh --image
# decides about every path changed since then, not only by this push: a build
# that failed or was cancelled in between is made up for.
#
# An image older than MAX_AGE_DAYS is built again: its system packages are not in
# the repository, and :latest must keep getting their updates.
#
# Anyone who can push an image can also set tags and labels, so those only help
# to find it. What decides is the signed provenance: GitHub must confirm that a
# push run of this workflow file, on main, at that commit, published this digest.
#
# Writes published=<index digest>, amd64=<digest> and arm64=<digest> to
# $GITHUB_OUTPUT when that holds and the image exists for both platforms. Writes
# nothing otherwise, and the caller builds. A registry or API error counts as
# "not published".
#
# Usage: IMAGE=ghcr.io/<owner>/<name> SHA=<commit> WORKFLOW=<file name> \
#   SOURCE_DIR=<checkout of SHA with its history> find-published-image.sh
# With WAIT=true, first waits while another push run of that workflow still
# builds this commit: it started earlier, so it finishes earlier than a new build.

set -euo pipefail

: "${IMAGE:?IMAGE is required}"
: "${SHA:?SHA is required}"
: "${WORKFLOW:?WORKFLOW is required}"
: "${SOURCE_DIR:?SOURCE_DIR is required}"
: "${GITHUB_REPOSITORY:?GITHUB_REPOSITORY is required}"
: "${GITHUB_OUTPUT:?GITHUB_OUTPUT is required}"
[[ "$SHA" =~ ^[0-9a-f]{40}$ ]] || { echo "SHA must be a full commit SHA: $SHA" >&2; exit 2; }
script_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
MAX_AGE_DAYS=7
index=$(mktemp)
trap 'rm -f "$index"' EXIT

# SHA, then the commits before it back to the last change that reaches the image.
same_image_commits() {
  local commit paths verdict
  echo "$SHA"
  "$script_dir/check-image-inputs.py" "$WORKFLOW" >&2 || {
    echo "::warning title=Every push builds this image::check-image-inputs.py $WORKFLOW failed, so no earlier image is reused. See the log above." >&2
    return 0
  }
  for commit in $(git -C "$SOURCE_DIR" rev-list --first-parent --skip=1 "$SHA"); do
    paths=$(git -C "$SOURCE_DIR" diff --name-only --no-renames "$commit" "$SHA") || return 0
    verdict=$("$script_dir/classify-node-changes.sh" --image "$WORKFLOW" /dev/stdout <<<"$paths") || return 0
    [ "$(tail -n 1 <<<"$verdict")" = image_reuse=true ] || {
      echo "Since ${commit:0:9}: $(head -n 1 <<<"$verdict")" >&2
      return 0
    }
    echo "$commit"
  done
}

# built_by_main COMMIT DIGEST
built_by_main() {
  local push_runs
  push_runs=$(gh attestation verify "oci://$IMAGE@$2" --repo "$GITHUB_REPOSITORY" \
    --cert-identity "https://github.com/$GITHUB_REPOSITORY/.github/workflows/$WORKFLOW@refs/heads/main" \
    --source-ref refs/heads/main --source-digest "$1" --deny-self-hosted-runners --format json \
    --jq '[.[] | select(.verificationResult.signature.certificate.buildTrigger == "push")] | length') || return 1
  [[ "$push_runs" =~ ^[1-9][0-9]*$ ]]
}

# find_image COMMIT
find_image() {
  local arch digest published image revision outputs
  docker buildx imagetools inspect --raw "$IMAGE:sha-$1" > "$index" || return 1
  published="sha256:$(sha256sum "$index" | cut -d ' ' -f 1)"
  built_by_main "$1" "$published" || {
    echo "$IMAGE@$published has no provenance from a push run of $WORKFLOW on main at $1" >&2
    return 1
  }
  outputs="published=$published"
  for arch in amd64 arm64; do
    digest=$(jq -er --arg arch "$arch" \
      '[.manifests[] | select(.platform.os == "linux" and .platform.architecture == $arch) | .digest]
       | if length == 1 then .[0] else error("expected one manifest") end' "$index") || return 1
    image=$(docker buildx imagetools inspect "$IMAGE@$digest" --format '{{json .Image}}') || return 1
    revision=$(jq -er '.config.Labels["org.opencontainers.image.revision"]' <<<"$image") || return 1
    [ "$revision" = "$1" ] || { echo "$IMAGE@$digest was built from $revision, not $1" >&2; return 1; }
    jq -e --argjson days "$MAX_AGE_DAYS" \
      'now - (.created | sub("\\.[0-9]+"; "") | fromdate) | . >= 0 and . < $days * 86400' <<<"$image" >/dev/null || {
      echo "$IMAGE@$digest is older than $MAX_AGE_DAYS days, or its age is unknown: $(jq -c .created <<<"$image")" >&2
      return 1
    }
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

commits=$(same_image_commits)
deadline=$(( $(date +%s) + ${WAIT_MINUTES:-100} * 60 ))
while :; do
  # Read first: a run that ends right after this has published and signed its image.
  building=$(other_builds)
  for commit in $commits; do
    if find_image "$commit"; then
      echo "::notice title=Nothing to build::$IMAGE already has this image: main built it from $commit."
      exit 0
    fi
  done
  [ "$building" -gt 0 ] && [ "$(date +%s)" -lt "$deadline" ] || break
  echo "$building other run(s) still build $SHA; waiting."
  sleep "${POLL_SECONDS:-60}"
done
echo "$IMAGE has no reusable image for $SHA; building it."
