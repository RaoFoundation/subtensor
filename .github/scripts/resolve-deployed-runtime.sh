#!/usr/bin/env bash
# Resolve the spec_version and commit that publish-deployed-runtime.yml builds.
#
# Prints `spec=`, `needed=` and `commit=` lines for $GITHUB_OUTPUT. Needs a
# full-history checkout of main (the workflow's own commit), INPUT_SPEC and
# INPUT_COMMIT from the dispatch, and GH_TOKEN for the release lookup.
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
spec_of() { git show "$1:runtime/src/lib.rs" | grep -Eo 'spec_version: *[0-9]+' | head -n 1 | grep -Eo '[0-9]+'; }

spec="${INPUT_SPEC:-}"
if [ -z "$spec" ]; then
  spec=$(.github/scripts/mainnet-finalized-runtime.sh | sed -n 's/^spec_version=//p')
  echo "mainnet runs spec_version $spec" >&2
fi
[[ "$spec" =~ ^[0-9]+$ ]] || { echo "spec_version must be an integer" >&2; exit 1; }
echo "spec=$spec"

if [ "$release_check" = true ]; then
  # Runtimes from the release train (and anything this workflow already
  # published) have their release; nothing to rebuild.
  if release_json=$(gh api "repos/$GITHUB_REPOSITORY/releases/tags/v${spec}" 2>/dev/null); then
    if [ "$(jq -r '.prerelease' <<<"$release_json")" = false ]; then
      echo "Release v${spec} is already published; nothing to do." >&2
      echo "needed=false"
      exit 0
    fi
    echo "v${spec} is a release-train pre-release; the watcher finalizes it." >&2
    exit 1
  fi
fi

commit="${INPUT_COMMIT:-}"
if [ -z "$commit" ]; then
  # Oldest first-parent commit on main whose runtime declares $spec.
  mapfile -t candidates < <(git log --first-parent --reverse --format=%H \
    -G "spec_version: *${spec}," origin/main -- runtime/src/lib.rs)
  for sha in "${candidates[@]}"; do
    if [ "$(spec_of "$sha")" = "$spec" ]; then commit=$sha; break; fi
  done
  : "${commit:?no commit on main sets spec_version $spec}"
fi
[[ "$commit" =~ ^[0-9a-f]{40}$ ]] || { echo "commit must be a full lowercase SHA" >&2; exit 1; }
git merge-base --is-ancestor "$commit" origin/main || { echo "$commit is not on main" >&2; exit 1; }
[ "$(spec_of "$commit")" = "$spec" ] \
  || { echo "$commit carries spec_version $(spec_of "$commit"), not $spec" >&2; exit 1; }

echo "Publishing runtime $spec from $commit" >&2
echo "commit=$commit"
echo "needed=true"
