#!/usr/bin/env bash
# Wait for an artifact of this workflow run and unpack it into DESTINATION.
# Tries the host artifact cache first.
set -euo pipefail

if [[ $# -ne 3 ]]; then
  echo "usage: $0 ARTIFACT_NAME PRODUCER_JOB_NAME DESTINATION" >&2
  exit 2
fi
name=$1
destination=$3
scripts=.github/scripts
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

"$scripts/wait-for-run-artifact.sh" "$name" "$2" "$tmp/artifact"
id=$(sed -n 's/^id=//p' "$tmp/artifact")
digest=$(sed -n 's/^digest=//p' "$tmp/artifact")

"$scripts/download-run-artifact.sh" "$id" "$name" "$digest" "$destination" "$tmp/cache"
if ! grep -qx 'local=true' "$tmp/cache"; then
  gh api "repos/$GITHUB_REPOSITORY/actions/artifacts/$id/zip" > "$tmp/artifact.zip"
  echo "${digest#sha256:}  $tmp/artifact.zip" | sha256sum --check --quiet
  mkdir -p "$destination"
  unzip -qo "$tmp/artifact.zip" -d "$destination"
fi
