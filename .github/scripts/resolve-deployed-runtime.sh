#!/usr/bin/env bash
# Resolve the spec_version and commit that publish-deployed-runtime.yml builds.
#
# Prints `spec=`, `needed=` and `commit=` lines for $GITHUB_OUTPUT. Needs a
# full-history checkout of main (the workflow's own commit), INPUT_SPEC and
# INPUT_COMMIT from the dispatch, and GH_TOKEN for the release lookup.
#
# AUTOMATIC=true is the start after a merge. It publishes only what the release
# app opened and merged itself: the app merges exactly the commit it made, so
# nobody else's change can get into such a release. Every other merge has
# nothing to publish here; a person can still start the workflow.
#
# The verify job and the independent srtool verification job both run this, so
# the verifier never builds a commit chosen by the job it checks.
# --no-release-check skips the "already published" lookup: the publish job may
# create the release while the verifier is still resolving.
set -euo pipefail

release_check=true
case "${1:-}" in
  "") ;;
  --no-release-check) release_check=false ;;
  *) echo "usage: $0 [--no-release-check]" >&2; exit 2 ;;
esac

[ "$GITHUB_REF" = refs/heads/main ] || { echo "dispatch from main" >&2; exit 1; }
repo="repos/$GITHUB_REPOSITORY"
spec_of() { git show "$1:runtime/src/lib.rs" | grep -Eo 'spec_version: *[0-9]+' | head -n 1 | grep -Eo '[0-9]+'; }
nothing_to_do() { echo "$1" >&2; echo "needed=false"; exit 0; }
live_spec() { .github/scripts/mainnet-finalized-runtime.sh | sed -n 's/^spec_version=//p'; }

commit="${INPUT_COMMIT:-}"
if [ "${AUTOMATIC:-false}" = true ]; then
  spec=$(spec_of "$GITHUB_SHA")
  [[ "$spec" =~ ^[0-9]+$ ]] || { echo "could not read the merged spec_version" >&2; exit 1; }
  echo "spec=$spec"

  # GitHub can take a moment to connect a merge with its pull request.
  number=""
  for pause in 5 10 20 0; do
    number=$(gh api "$repo/commits/$GITHUB_SHA/pulls" \
      --jq "[.[] | select(.merge_commit_sha == \"$GITHUB_SHA\")][0].number // empty")
    if [ -n "$number" ] || [ "$pause" -eq 0 ]; then break; fi
    sleep "$pause"
  done
  [ -n "$number" ] || nothing_to_do "$GITHUB_SHA is not the merge of a pull request."
  pull=$(gh api "$repo/pulls/$number")
  jq -e --arg spec "$spec" '
    .user.login == "raofoundation-releases[bot]"
      and .merged_by.login == "raofoundation-releases[bot]"
      and .base.ref == "main" and .head.ref == "release-\($spec)-deployed"' <<<"$pull" >/dev/null \
    || nothing_to_do "Pull request #$number was not opened and merged by the release app. If mainnet runs its runtime and no release train published it, start this workflow by hand."

  # Main can move on before the merge. The merge then also holds those changes,
  # and only the pull request's own commit is the source that was deployed.
  commit=$(jq -er '.head.sha' <<<"$pull")
  [ "$(git rev-parse "$GITHUB_SHA^2")" = "$commit" ] \
    || { echo "$GITHUB_SHA does not merge $commit" >&2; exit 1; }

  if [ "$release_check" = true ]; then
    live=$(live_spec)
    # The runtime may already be followed by a newer one; it still ran.
    [ "$live" -ge "$spec" ] || { echo "mainnet runs $live; runtime $spec is not live" >&2; exit 1; }
    # A tag without a release is an earlier run of this workflow that failed.
    tag=$(gh api "$repo/git/matching-refs/tags/v${spec}" \
      --jq ".[] | select(.ref == \"refs/tags/v${spec}\") | .object.sha")
    [ -z "$tag" ] || [ "$tag" = "$commit" ] \
      || { echo "the tag v${spec} points at $tag, not at $commit" >&2; exit 1; }
  fi
else
  spec="${INPUT_SPEC:-}"
  if [ -z "$spec" ]; then
    spec=$(live_spec)
    echo "mainnet runs spec_version $spec" >&2
  fi
  [[ "$spec" =~ ^[0-9]+$ ]] || { echo "spec_version must be an integer" >&2; exit 1; }
  echo "spec=$spec"
fi

if [ "$release_check" = true ]; then
  # Runtimes from the release train (and anything this workflow already
  # published) have their release; nothing to rebuild.
  if release_json=$(gh api "$repo/releases/tags/v${spec}" 2>/dev/null); then
    [ "$(jq -r '.prerelease' <<<"$release_json")" != false ] \
      || nothing_to_do "Release v${spec} is already published; nothing to do."
    echo "v${spec} is a release-train pre-release; the watcher finalizes it." >&2
    exit 1
  fi
fi

if [ -z "$commit" ]; then
  # Oldest first-parent commit on main whose runtime declares $spec.
  mapfile -t candidates < <(git log --first-parent --reverse --format=%H \
    -G "spec_version: *${spec}," origin/main -- runtime/src/lib.rs)
  for sha in "${candidates[@]}"; do
    if [ "$(spec_of "$sha")" = "$spec" ]; then commit=$sha; break; fi
  done
  : "${commit:?no commit on main sets spec_version $spec}"
  # As above: a merge that also holds other changes is not what was deployed.
  if head=$(git rev-parse --quiet --verify "$commit^2") \
      && [ "$(spec_of "$head")" = "$spec" ] && ! git diff --quiet "$head" "$commit"; then
    commit=$head
  fi
fi
[[ "$commit" =~ ^[0-9a-f]{40}$ ]] || { echo "commit must be a full lowercase SHA" >&2; exit 1; }
git merge-base --is-ancestor "$commit" origin/main || { echo "$commit is not on main" >&2; exit 1; }
[ "$(spec_of "$commit")" = "$spec" ] \
  || { echo "$commit carries spec_version $(spec_of "$commit"), not $spec" >&2; exit 1; }

echo "Publishing runtime $spec from $commit" >&2
echo "commit=$commit"
echo "needed=true"
