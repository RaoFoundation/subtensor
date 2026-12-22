#!/usr/bin/env bash
# Wait for this run's `node-subtensor-NODE` artifact (node and runtime wasm) and
# unpack it into target/release. Tries the host artifact cache first.
set -euo pipefail

if [[ $# -ne 2 ]]; then
  echo "usage: $0 release|fast PRODUCER_JOB_NAME" >&2
  exit 2
fi
name="node-subtensor-$1"
scripts=.github/scripts
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

"$scripts/wait-for-run-artifact.sh" "$name" "$2" "$tmp/artifact"
id=$(sed -n 's/^id=//p' "$tmp/artifact")
digest=$(sed -n 's/^digest=//p' "$tmp/artifact")

"$scripts/download-run-artifact.sh" "$id" "$name" "$digest" target/release "$tmp/cache"
if ! grep -qx 'local=true' "$tmp/cache"; then
  gh api "repos/$GITHUB_REPOSITORY/actions/artifacts/$id/zip" > "$tmp/artifact.zip"
  echo "${digest#sha256:}  $tmp/artifact.zip" | sha256sum --check --quiet
  mkdir -p target/release
  unzip -qo "$tmp/artifact.zip" -d target/release
fi
test -s target/release/node-subtensor
