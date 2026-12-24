#!/usr/bin/env bash
# Shared Substrate finalized-runtime JSON-RPC probe and streaming Blake2b-256
# wasm hashing helpers (M12, M14, L2, L7).

substrate_rpc_payload() {
  local method="${1:?method required}" params="${2:?params JSON required}"
  jq -cn --arg method "$method" --argjson params "$params" \
    '{id: 1, jsonrpc: "2.0", method: $method, params: $params}'
}

substrate_rpc() {
  local url="${1:?RPC URL required}" method="${2:?method required}" params="${3:?params JSON required}"
  local max_time=30 conn_timeout=10 rem clamped=false rc=0
  # L2 + H-5: clamp curl timeout by optional SUBSTRATE_RPC_DEADLINE (unix epoch seconds)
  # and map deadline-clamped curl exit 28 cleanly to 124 so callers distinguish deadline
  # expiry from genuine RPC outages.
  if [ -n "${SUBSTRATE_RPC_DEADLINE:-}" ]; then
    rem=$(( SUBSTRATE_RPC_DEADLINE - $(date +%s) ))
    if [ "$rem" -le 0 ]; then
      return 124
    fi
    if [ "$rem" -lt "$max_time" ]; then
      max_time="$rem"
      clamped=true
    fi
    if [ "$rem" -lt "$conn_timeout" ]; then
      conn_timeout="$rem"
      clamped=true
    fi
  fi
  substrate_rpc_payload "$method" "$params" \
    | curl -sSf --connect-timeout "$conn_timeout" --max-time "$max_time" \
      -H "Content-Type: application/json" -d @- "$url" || rc=$?
  if [ "$rc" -eq 28 ] && [ -n "${SUBSTRATE_RPC_DEADLINE:-}" ]; then
    if [ "$clamped" = "true" ] || [ "$(date +%s)" -ge "$SUBSTRATE_RPC_DEADLINE" ]; then
      return 124
    fi
  fi
  return "$rc"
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

# L-18: single shared parser for key=value finalized-runtime output produced by
# `substrate_finalized_runtime` / `mainnet-finalized-runtime.sh`.
substrate_parse_finalized_runtime() {
  local probe="${1:?probe output required}"
  SUBSTRATE_FINALIZED_HEAD=$(sed -n 's/^finalized_head=//p' <<<"$probe" | head -n 1)
  SUBSTRATE_SPEC_VERSION=$(sed -n 's/^spec_version=//p' <<<"$probe" | head -n 1)
  SUBSTRATE_CODE_HASH=$(sed -n 's/^code_hash=//p' <<<"$probe" | head -n 1)
  [[ "$SUBSTRATE_SPEC_VERSION" =~ ^[0-9]+$ ]] || return 1
  [[ "$SUBSTRATE_CODE_HASH" =~ ^0x[0-9a-f]{64}$ ]] || return 1
  if [ -n "$SUBSTRATE_FINALIZED_HEAD" ] && ! [[ "$SUBSTRATE_FINALIZED_HEAD" =~ ^0x[0-9a-f]{64}$ ]]; then
    return 1
  fi
}
