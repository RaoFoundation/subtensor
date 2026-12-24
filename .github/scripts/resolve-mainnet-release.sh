#!/usr/bin/env bash
# Resolves the immutable release tag for an image built from the mainnet
# mirror. The mirror moves only after watch-mainnet-release.yml verifies the
# finalized on-chain runtime. Before anything is published as a release image,
# re-check that the built commit is still the mirror head and carries the
# lightweight v<spec_version> tag reserved by the release train.

set -euo pipefail

script_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
source "$script_dir/gh-api-retry.sh"

source_dir="${1:?usage: resolve-mainnet-release.sh <source-dir> [output-file]}"
output_file="${2:-${GITHUB_OUTPUT:-}}"
: "${output_file:?pass an output file or set GITHUB_OUTPUT}"
: "${GITHUB_REPOSITORY:?GITHUB_REPOSITORY is required}"

sha=$(git -C "$source_dir" rev-parse HEAD)
spec=$(python3 "$script_dir/check-release-notes.py" spec --file "$source_dir/runtime/src/lib.rs")
release_tag="v${spec:?could not parse spec_version from $source_dir/runtime/src/lib.rs}"

mainnet_sha=$(gh_api "repos/$GITHUB_REPOSITORY/git/ref/heads/mainnet" --jq '.object.sha')
[[ "$mainnet_sha" == "$sha" ]] || {
  echo "mainnet mirror is at $mainnet_sha; refusing to publish $sha as a mainnet release" >&2
  exit 1
}

# L2: reuse shared retrying lightweight Git tag verifier in gh-api-retry.sh.
gh_verify_lightweight_tag "$release_tag" "$sha" >/dev/null

echo "release_tag=$release_tag" >> "$output_file"
