#!/usr/bin/env bash
# Prints the runtime spec_version that mainnet ran immediately before the
# runtime SPEC_VERSION, as previous_spec=<n>.
#
# If SPEC_VERSION is enacted on mainnet, this is the spec of the finalized
# block just before the first block that ran it. If SPEC_VERSION is not
# enacted yet (a proposed upgrade), this is the spec mainnet runs now.
# Spec numbers can be skipped (mainnet went from 499 straight to 501), so
# the previous spec is never assumed to be SPEC_VERSION - 1.
#
# Historical state needs an archive endpoint.
#
# Usage: previous-mainnet-spec.sh SPEC_VERSION

set -euo pipefail

spec="${1:?spec_version required}"
[[ "$spec" =~ ^[0-9]+$ ]] || { echo "spec_version must be an integer" >&2; exit 1; }
: "${ARCHIVE_HTTP:?ARCHIVE_HTTP is required}"

rpc() {
  local body response wait
  body=$(jq -cn --arg method "$1" --argjson params "$2" \
    '{id: 1, jsonrpc: "2.0", method: $method, params: $params}')
  for _ in 1 2 3 4 5 6; do
    response=$(curl -sS --retry 3 -H "Content-Type: application/json" -d "$body" "$ARCHIVE_HTTP") || true
    if wait=$(jq -er '.retry_after_seconds | numbers' <<<"$response" 2>/dev/null); then
      sleep "$wait"
      continue
    fi
    jq -e 'has("result")' <<<"$response" >/dev/null 2>&1 && { printf '%s\n' "$response"; return 0; }
    echo "archive RPC $1 failed: ${response:0:200}" >&2
    return 1
  done
  echo "archive RPC $1 still rate-limited" >&2
  return 1
}
hash_at() {
  rpc chain_getBlockHash "[$1]" | jq -er '.result | strings | select(test("^0x[0-9a-f]{64}$"))'
}
spec_at() {
  rpc state_getRuntimeVersion "$(jq -cn --arg b "$1" '[$b]')" | jq -er '.result.specVersion | numbers'
}

finalized=$(rpc chain_getFinalizedHead '[]' | jq -er '.result | strings')
head=$(rpc chain_getHeader "$(jq -cn --arg b "$finalized" '[$b]')" | jq -er '.result.number')
head=$((head))
current_spec=$(spec_at "$finalized")

if (( current_spec < spec )); then
  # Not enacted yet: mainnet still runs the previous runtime.
  printf 'previous_spec=%s\n' "$current_spec"
  exit 0
fi

# Smallest finalized block whose runtime is at least $spec.
lo=0 hi=$head
while (( lo < hi )); do
  mid=$(( (lo + hi) / 2 ))
  s=$(spec_at "$(hash_at "$mid")")
  if (( s >= spec )); then hi=$mid; else lo=$((mid + 1)); fi
done
found=$(spec_at "$(hash_at "$lo")")
(( found == spec )) || { echo "spec $spec never ran on mainnet" >&2; exit 1; }
(( lo > 0 )) || { echo "spec $spec is the first runtime on mainnet" >&2; exit 1; }
previous_spec=$(spec_at "$(hash_at "$((lo - 1))")")
(( previous_spec < spec )) || { echo "block before spec $spec runs spec $previous_spec" >&2; exit 1; }

printf 'previous_spec=%s\n' "$previous_spec"
