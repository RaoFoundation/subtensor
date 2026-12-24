#!/usr/bin/env bash
# Shared Substrate finalized-runtime JSON-RPC probe and streaming Blake2b-256
# wasm hashing helpers (M12, M14, L2, L7).

substrate_rpc() {
  local url="${1:?RPC URL required}" method="${2:?method required}" params="${3:?params JSON required}"
  local max_time=30 conn_timeout=10 rem
  # L2: clamp curl timeout by optional SUBSTRATE_RPC_DEADLINE (unix epoch seconds).
  if [ -n "${SUBSTRATE_RPC_DEADLINE:-}" ]; then
    rem=$(( SUBSTRATE_RPC_DEADLINE - $(date +%s) ))
    if [ "$rem" -le 0 ]; then
      return 124
    fi
    [ "$rem" -lt "$max_time" ] && max_time="$rem"
    [ "$rem" -lt "$conn_timeout" ] && conn_timeout="$rem"
  fi
  jq -cn --arg method "$method" --argjson params "$params" \
    '{id: 1, jsonrpc: "2.0", method: $method, params: $params}' \
    | curl -sSf --connect-timeout "$conn_timeout" --max-time "$max_time" \
      -H "Content-Type: application/json" -d @- "$url"
}

substrate_wasm_code_hash() {
  local wasm="${1:?wasm path required}" digest sdir
  [ -s "$wasm" ] || { echo "runtime wasm $wasm is missing" >&2; return 2; }
  sdir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
  # L5 + M12: reuse release_archive.py streaming blake2b-256 helper and fail closed on error.
  digest=$(python3 "$sdir/release_archive.py" digest-file blake2b-256 "$wasm") || return 2
  [[ "$digest" =~ ^[0-9a-f]{64}$ ]] || { echo "invalid blake2b digest for $wasm: $digest" >&2; return 2; }
  printf '0x%s\n' "$digest"
}

# M14 + M-4: strictly validate head (^0x[0-9a-fA-F]{64}$), non-negative integer specVersion,
# and storage hash (^0x[0-9a-fA-F]{64}$), propagating deadline exit 124 cleanly.
substrate_finalized_runtime() {
  local url="${1:?RPC URL required}"
  local raw head spec hash rc=0
  raw=$(substrate_rpc "$url" chain_getFinalizedHead '[]') || rc=$?
  [ "$rc" -eq 0 ] || return "$rc"
  head=$(jq -er '.result | strings | select(test("^0x[0-9a-fA-F]{64}$")) | ascii_downcase' <<<"$raw") || return 1
  raw=$(substrate_rpc "$url" state_getRuntimeVersion "$(jq -cn --arg block "$head" '[$block]')") || rc=$?
  [ "$rc" -eq 0 ] || return "$rc"
  spec=$(jq -er '.result.specVersion | numbers | select(. == floor and . >= 0)' <<<"$raw") || return 1
  # 0x3a636f6465 is the storage key ":code".
  raw=$(substrate_rpc "$url" state_getStorageHash "$(jq -cn --arg block "$head" '["0x3a636f6465", $block]')") || rc=$?
  [ "$rc" -eq 0 ] || return "$rc"
  hash=$(jq -er '.result | strings | select(test("^0x[0-9a-fA-F]{64}$")) | ascii_downcase' <<<"$raw") || return 1
  printf 'finalized_head=%s\nspec_version=%s\ncode_hash=%s\n' "$head" "$spec" "$hash"
}
