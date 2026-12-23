#!/usr/bin/env bash
# Wait for an artifact of this workflow run and unpack it into DESTINATION.
# Tries the host artifact cache first.
#
# Use this instead of wait-for-run-artifact.sh followed by
# actions/download-artifact: that action looks the name up in another service,
# which can miss an artifact for a moment after the API lists it.
set -euo pipefail

if [[ $# -ne 3 ]]; then
  echo "usage: $0 ARTIFACT_NAME PRODUCER_JOB_NAME DESTINATION" >&2
  exit 2
fi
name=$1
destination=$3
scripts=$(dirname "${BASH_SOURCE[0]}")
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

"$scripts/wait-for-run-artifact.sh" "$name" "$2" "$tmp/artifact"
id=$(sed -n 's/^id=//p' "$tmp/artifact")
digest=$(sed -n 's/^digest=//p' "$tmp/artifact")

"$scripts/download-run-artifact.sh" "$id" "$name" "$digest" "$destination" "$tmp/cache"
if ! grep -qx 'local=true' "$tmp/cache"; then
  attempt=1
  until "$scripts/download-url.sh" \
      "${GITHUB_API_URL:-https://api.github.com}/repos/$GITHUB_REPOSITORY/actions/artifacts/$id/zip" \
      "$tmp/artifact.zip" --header "Authorization: Bearer $GH_TOKEN" &&
    echo "${digest#sha256:}  $tmp/artifact.zip" | sha256sum --check --quiet; do
    if ((attempt == 5)); then
      echo "::error::downloading $name failed $attempt times"
      exit 1
    fi
    echo "Downloading $name failed (attempt $attempt); retrying in $((attempt * 3))s." >&2
    sleep $((attempt * 3))
    attempt=$((attempt + 1))
  done
  mkdir -p "$destination"
  unzip -qo "$tmp/artifact.zip" -d "$destination"
fi
