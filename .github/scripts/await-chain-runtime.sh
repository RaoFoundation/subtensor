#!/usr/bin/env bash
# Succeeds as soon as the chain's latest finalized block holds exactly this
# runtime: the spec_version and the hash of the wasm. Fails after WAIT_SECONDS.
#
# Usage: await-chain-runtime.sh <https-rpc-url> <spec_version> <wasm-file>

set -euo pipefail

url="${1:?https RPC URL required}"
spec="${2:?spec_version required}"
wasm="${3:?wasm file required}"
wait_seconds="${WAIT_SECONDS:-120}"
[ -s "$wasm" ] || { echo "runtime wasm $wasm is missing" >&2; exit 2; }

rpc() {
  jq -cn --arg method "$1" --argjson params "$2" \
    '{id: 1, jsonrpc: "2.0", method: $method, params: $params}' \
    | curl -sSf --connect-timeout 10 --max-time 30 \
      -H "Content-Type: application/json" -d @- "$url"
}

# Prints "<spec_version> <code hash>" of the latest finalized block.
finalized_runtime() {
  local head at found hash
  head=$(rpc chain_getFinalizedHead '[]' | jq -er '.result | strings') || return 1
  at=$(jq -cn --arg block "$head" '[$block]')
  found=$(rpc state_getRuntimeVersion "$at" | jq -er '.result.specVersion | numbers') || return 1
  # 0x3a636f6465 is the storage key ":code".
  at=$(jq -cn --arg block "$head" '["0x3a636f6465", $block]')
  hash=$(rpc state_getStorageHash "$at" | jq -er '.result | strings') || return 1
  echo "$found $hash"
}

expected="$spec 0x$(python3 -c '
import hashlib, sys
with open(sys.argv[1], "rb") as wasm:
    print(hashlib.blake2b(wasm.read(), digest_size=32).hexdigest())
' "$wasm")"

deadline=$(( $(date +%s) + wait_seconds ))
runtime=
while :; do
  if runtime=$(finalized_runtime) && [ "$runtime" = "$expected" ]; then
    echo "$url finalized spec $spec with this wasm."
    exit 0
  fi
  [ "$(date +%s)" -lt "$deadline" ] || break
  sleep "${POLL_SECONDS:-3}"
done
echo "::error::$url does not run this wasm after $wait_seconds seconds: expected '$expected', the latest finalized block has '${runtime:-no answer}'." >&2
exit 1
