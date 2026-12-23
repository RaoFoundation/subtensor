#!/usr/bin/env bash
# Put the node that Bittensor TS Checks built for this pull request's base commit
# at DESTINATION/node-subtensor, unless it is already there. ARTIFACT is the
# "ID DIGEST SIZE" that find-base-node-artifact.sh found for ARTIFACT_NAME.
#
# That node is an unpatched `cargo build --profile release [--features
# fast-runtime] -p node-subtensor`. It carries the base commit's runtime, so it
# must run with this revision's wasm, and only after verify-base-node-runtime.py
# accepted the pair: a job that starts from the base node publishes its wasm
# without a node when it did, and with a node built from this revision otherwise.
set -euo pipefail

if [[ $# -ne 3 ]]; then
  echo "usage: $0 ARTIFACT_NAME ARTIFACT DESTINATION" >&2
  exit 2
fi
destination=$3
[[ ! -s "$destination/node-subtensor" ]] || exit 0

read -r id digest size <<< "$2"
output=$(mktemp)
trap 'rm -f "$output"' EXIT
rm -rf "$destination"
"$(dirname "${BASH_SOURCE[0]}")/download-artifact.sh" "$id" "$1" "$digest" "$size" "$destination" "$output"
test -s "$destination/node-subtensor"
chmod +x "$destination/node-subtensor"
