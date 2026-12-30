#!/usr/bin/env bash
# Checks that a chain keeps working after an upgrade. Waits for a finalized
# block that a runtime of at least this spec_version built, which means its
# parent already had that runtime, and then for a later finalized block.
# Fails after WAIT_SECONDS.
#
# Usage: check-chain-progress.sh <https-rpc-url> <spec_version>

set -euo pipefail

url="${1:?https RPC URL required}"
spec="${2:?spec_version required}"
[[ "$spec" =~ ^[0-9]+$ ]] || { echo "spec_version must be an integer" >&2; exit 2; }
wait_seconds="${WAIT_SECONDS:-300}"

rpc() {
  jq -cn --arg method "$1" --argjson params "$2" \
    '{id: 1, jsonrpc: "2.0", method: $method, params: $params}' \
    | curl -sSf --connect-timeout 10 --max-time 30 \
      -H "Content-Type: application/json" -d @- "$url"
}

# Prints "<number> <spec_version that built it> <parent hash>" of the latest finalized block.
finalized_block() {
  local head header parent_hash parent built_by
  head=$(rpc chain_getFinalizedHead '[]' | jq -ec '[.result | strings]') || return 1
  header=$(rpc chain_getHeader "$head" | jq -ec '.result | objects') || return 1
  parent_hash=$(jq -er '.parentHash | strings' <<<"$header") || return 1
  parent=$(jq -cn --arg block "$parent_hash" '[$block]')
  built_by=$(rpc state_getRuntimeVersion "$parent" | jq -er '.result.specVersion | numbers') || return 1
  echo "$(( $(jq -er '.number | strings' <<<"$header") )) $built_by $parent_hash"
}

# Prints the spec_version that built <block_hash> (i.e. its parent's runtime).
block_built_by() {
  local at header grandparent
  at=$(jq -cn --arg block "$1" '[$block]')
  header=$(rpc chain_getHeader "$at" | jq -ec '.result | objects') || return 1
  grandparent=$(jq -ec '[.parentHash | strings]' <<<"$header") || return 1
  rpc state_getRuntimeVersion "$grandparent" | jq -er '.result.specVersion | numbers'
}

deadline=$(( $(date +%s) + wait_seconds ))
first=
last="no answer"
while :; do
  if block=$(finalized_block); then
    read -r number built_by parent_hash <<<"$block"
    last="block $number, built by spec $built_by"
    if [ "$built_by" -ge "$spec" ]; then
      if [ -z "$first" ]; then
        # If the chain already finalized at least two blocks under >= spec while
        # this job was starting up, its parent was also built by >= spec.
        if [ "$number" -ge 2 ] \
            && parent_built_by=$(block_built_by "$parent_hash") \
            && [ "$parent_built_by" -ge "$spec" ]; then
          echo "finalized: block $((number - 1)), built by spec $parent_built_by"
          echo "finalized: $last. The chain keeps going after the upgrade."
          exit 0
        fi
        first=$number
        echo "finalized: $last"
      elif [ "$number" -gt "$first" ]; then
        echo "finalized: $last. The chain keeps going after the upgrade."
        exit 0
      fi
    fi
  fi
  [ "$(date +%s)" -lt "$deadline" ] || break
  sleep "${POLL_SECONDS:-2}"
done
echo "::error::$url did not finalize two blocks built by spec $spec within $wait_seconds seconds. Latest finalized: $last." >&2
exit 1
