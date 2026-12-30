#!/usr/bin/env bash
# Succeeds (exit 0) as soon as the chain's latest finalized block holds exactly
# this runtime: the spec_version and the hash of the wasm.
# Exits 3 immediately if the finalized block already moved to a newer
# spec_version or a different wasm at this spec_version (irreversible).
# Exits 1 after WAIT_SECONDS (or BEST_DEADLINE_SECONDS) on finality lag or RPC errors.
#
# Usage: await-chain-runtime.sh <https-rpc-url> <spec_version> <wasm-file>

set -euo pipefail

url="${1:?https RPC URL required}"
spec="${2:?spec_version required}"
wasm="${3:?wasm file required}"
wait_seconds="${WAIT_SECONDS:-120}"
best_deadline_seconds="${BEST_DEADLINE_SECONDS:-}"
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

# Prints "<spec_version> <code hash>" of the current best block.
best_runtime() {
  local found hash
  found=$(rpc state_getRuntimeVersion '[]' | jq -er '.result.specVersion | numbers') || return 1
  hash=$(rpc state_getStorageHash '["0x3a636f6465"]' | jq -er '.result | strings') || return 1
  echo "$found $hash"
}

expected="$spec 0x$(python3 -c '
import hashlib, sys
with open(sys.argv[1], "rb") as wasm:
    print(hashlib.blake2b(wasm.read(), digest_size=32).hexdigest())
' "$wasm")"

start=$(date +%s)
deadline=$(( start + wait_seconds ))
best_deadline=
if [ -n "$best_deadline_seconds" ]; then
  best_deadline=$(( start + best_deadline_seconds ))
fi
runtime=
while :; do
  if runtime=$(finalized_runtime); then
    if [ "$runtime" = "$expected" ]; then
      echo "$url finalized spec $spec with this wasm."
      exit 0
    fi
    read -r found_spec _ <<<"$runtime"
    if [ "$found_spec" -ge "$spec" ]; then
      echo "$url already finalized '$runtime' (expected '$expected')." >&2
      exit 3
    fi
  fi
  now=$(date +%s)
  if [ -n "$best_deadline" ] && [ "$now" -ge "$best_deadline" ]; then
    if best=$(best_runtime) && [ "$best" != "$expected" ]; then
      echo "::warning::$url best block still has '$best' after $best_deadline_seconds seconds (expected '$expected'); giving up on this attempt." >&2
      exit 1
    fi
    # Either the best block already runs this wasm (waiting on finality) or the
    # RPC call was inconclusive: wait out the full WAIT_SECONDS deadline.
    best_deadline=
  fi
  [ "$now" -lt "$deadline" ] || break
  sleep "${POLL_SECONDS:-2}"
done
echo "::error::$url does not run this wasm after $wait_seconds seconds: expected '$expected', the latest finalized block has '${runtime:-no answer}'." >&2
exit 1
