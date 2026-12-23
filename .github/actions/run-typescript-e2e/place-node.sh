#!/usr/bin/env bash
# Put the node to test at target/release/node-subtensor, once the downloads that
# "Start fetching the node and bittensor-ts" began have finished: the one that
# came with the tested wasm, or else the base commit's, which was verified with it.
set -euo pipefail

background=$(dirname "${BASH_SOURCE[0]}")/background.sh
node=target/release/node-subtensor

[[ ! -e "$RUNNER_TEMP/background-node.lock" ]] || "$background" wait node
if [[ -n "${RUNTIME:-}" && -s "$RUNNER_TEMP/$RUNTIME/node-subtensor" ]]; then
  install -D "$RUNNER_TEMP/$RUNTIME/node-subtensor" "$node"
elif [[ ! -s "$node" ]]; then
  "$background" wait base-node || echo "::warning::downloading the base node failed; trying again"
  .github/scripts/fetch-base-node.sh "node-subtensor-$NODE" "$BASE_NODE" "$RUNNER_TEMP/base-node"
  install -D "$RUNNER_TEMP/base-node/node-subtensor" "$node"
fi
chmod +x "$node"
