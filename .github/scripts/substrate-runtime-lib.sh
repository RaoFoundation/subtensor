#!/usr/bin/env bash
# Shared Substrate finalized-runtime JSON-RPC probe and streaming Blake2b-256
# wasm hashing helpers (M14, L7).

substrate_rpc() {
  local url="${1:?RPC URL required}" method="${2:?method required}" params="${3:?params JSON required}"
  jq -cn --arg method "$method" --argjson params "$params" \
    '{id: 1, jsonrpc: "2.0", method: $method, params: $params}' \
    | curl -sSf --connect-timeout 10 --max-time 30 \
      -H "Content-Type: application/json" -d @- "$url"
}

substrate_wasm_code_hash() {
  local wasm="${1:?wasm path required}"
  [ -s "$wasm" ] || { echo "runtime wasm $wasm is missing" >&2; return 2; }
  printf '0x%s\n' "$(python3 - "$wasm" <<'PY'
import hashlib, sys
h = hashlib.blake2b(digest_size=32)
with open(sys.argv[1], "rb") as fh:
    while chunk := fh.read(65536):
        h.update(chunk)
print(h.hexdigest())
PY
  )"
}

# M14: strictly validate head (^0x[0-9a-fA-F]{64}$), non-negative integer specVersion,
# and storage hash (^0x[0-9a-fA-F]{64}$) so malformed RPC responses fail cleanly.
substrate_finalized_runtime() {
  local url="${1:?RPC URL required}"
  local head spec hash
  head=$(substrate_rpc "$url" chain_getFinalizedHead '[]' \
    | jq -er '.result | strings | select(test("^0x[0-9a-fA-F]{64}$")) | ascii_downcase') || return 1
  spec=$(substrate_rpc "$url" state_getRuntimeVersion "$(jq -cn --arg block "$head" '[$block]')" \
    | jq -er '.result.specVersion | numbers | select(. == floor and . >= 0)') || return 1
  # 0x3a636f6465 is the storage key ":code".
  hash=$(substrate_rpc "$url" state_getStorageHash "$(jq -cn --arg block "$head" '["0x3a636f6465", $block]')" \
    | jq -er '.result | strings | select(test("^0x[0-9a-fA-F]{64}$")) | ascii_downcase') || return 1
  printf 'finalized_head=%s\nspec_version=%s\ncode_hash=%s\n' "$head" "$spec" "$hash"
}
